//! CLI handlers for `qioqio-harness asset ...`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use qioqio_assets::{
    AssetError, AssetGraphDirection, AssetGraphQuery, AssetKind, AssetMatrixQuery,
    AssetMatrixSummary, AssetPathQuery, AssetQuery, AssetRecord, AssetScope, AssetSpacePaths,
    AssetStore, LinkAssetInput, LinkState, NewAssetInput, Sensitivity, StructuredFormat,
    StructuredImportSpec, UpdateAssetInput, UpsertMatchPolicy, export_records_csv,
    export_records_jsonl, parse_structured_file,
};
use qioqio_facts::{
    AnalysisAspect, EvidenceKind, EvidenceRelation, FactKind, FactStore, NewEvidenceInput,
    NewFactInput, OriginRef, OutcomeClass, ScopeSpec, Testability, Visibility,
};
use serde_json::{Value, json};

use crate::commands::{
    AssetArgs, AssetCommand, AssetExportArgs, AssetImportArgs, AssetPutArgs, AssetUpdateArgs,
};

fn resolve_paths(args: &AssetArgs) -> Result<AssetSpacePaths> {
    let workdir = if args.workdir.as_os_str().is_empty() {
        None
    } else {
        Some(args.workdir.as_path())
    };
    Ok(AssetSpacePaths::resolve(
        workdir,
        None,
        args.session_dir.as_deref(),
    )?)
}

fn dir_for_scope(paths: &AssetSpacePaths, scope: AssetScope) -> Result<PathBuf> {
    match paths.dir_for(scope) {
        Some(p) => Ok(p.to_path_buf()),
        None => bail!(
            "scope '{}' has no resolved directory (pass --session-dir or set QIOQIO_ASSET_SESSION_DIR / --workdir)",
            scope
        ),
    }
}

fn open_scope_store(
    paths: &AssetSpacePaths,
    scope: AssetScope,
    create_if_missing: bool,
) -> Result<Option<(AssetScope, AssetStore)>> {
    let Some(dir) = paths.dir_for(scope) else {
        return Ok(None);
    };
    if !create_if_missing && !AssetSpacePaths::db_path(dir).is_file() {
        return Ok(None);
    }
    let store = AssetStore::open(dir, scope)?;
    Ok(Some((scope, store)))
}

fn open_target_scopes(
    paths: &AssetSpacePaths,
    scope_raw: &str,
) -> Result<Vec<(AssetScope, AssetStore)>> {
    if scope_raw.trim().eq_ignore_ascii_case("all") {
        let mut out = Vec::new();
        for scope in [AssetScope::Session, AssetScope::Project, AssetScope::Global] {
            if let Some(pair) = open_scope_store(paths, scope, false)? {
                out.push(pair);
            }
        }
        return Ok(out);
    }
    let scope = AssetScope::parse_strict(scope_raw)?;
    match open_scope_store(paths, scope, false)? {
        Some(pair) => Ok(vec![pair]),
        None => {
            // Validate that scope itself is configured (e.g. session requires --session-dir).
            let _ = dir_for_scope(paths, scope)?;
            Ok(Vec::new())
        }
    }
}

fn resolve_input_file_path(raw: &Path, workdir: &Path) -> PathBuf {
    if raw.is_absolute() {
        return raw.to_path_buf();
    }
    let joined = workdir.join(raw);
    if joined.exists() || !raw.exists() {
        joined
    } else {
        raw.to_path_buf()
    }
}

fn asset_json_with_path(asset: &AssetRecord, store: &AssetStore) -> Value {
    let local_path = store
        .resolved_local_path(asset)
        .map(|p| p.to_string_lossy().into_owned());
    let mut v = serde_json::to_value(asset).unwrap_or_else(|_| json!({}));
    if let Some(map) = v.as_object_mut() {
        map.insert("local_path".to_owned(), json!(local_path));
    }
    v
}

pub async fn exec_asset(args: AssetArgs) -> Result<Value> {
    let paths = resolve_paths(&args)?;
    let workdir = args.workdir.clone();

    match args.command {
        AssetCommand::Put(boxed) => {
            let AssetPutArgs {
                scope: scope_raw,
                kind: kind_raw,
                title,
                summary,
                file,
                external,
                content,
                mime_type,
                attrs,
                tags,
                status,
                sensitivity: sens_raw,
                upsert,
                upsert_attr,
            } = *boxed;

            let scope = AssetScope::parse_strict(&scope_raw)?;
            let kind = AssetKind::parse_strict(&kind_raw)?;
            let sensitivity = Sensitivity::parse_strict(&sens_raw)?;
            if sensitivity == Sensitivity::Secret && scope != AssetScope::Session {
                bail!(
                    "sensitivity='secret' assets are strictly confined to 'session' scope (got '{scope}')"
                );
            }

            let attrs_json: BTreeMap<String, Value> = match attrs {
                Some(raw) if !raw.trim().is_empty() => {
                    let val: Value =
                        serde_json::from_str(&raw).context("parse --attrs as JSON object")?;
                    let obj = val
                        .as_object()
                        .ok_or_else(|| anyhow::anyhow!("--attrs must be a JSON object"))?;
                    obj.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
                }
                _ => BTreeMap::new(),
            };

            let mut input = if let Some(file_path) = file {
                let resolved = resolve_input_file_path(&file_path, &workdir);
                let mut inp = if external {
                    NewAssetInput::external_ref(kind, title, resolved)
                } else {
                    NewAssetInput::managed_blob_file(kind, title, resolved)
                };
                if let Some(text) = content {
                    inp.inline_text = Some(text);
                }
                inp
            } else if let Some(text) = content {
                NewAssetInput::inline(kind, title, text)
            } else {
                bail!("asset put requires either --file <path> or --content <text>");
            };

            input.summary = summary;
            if mime_type.is_some() {
                input.mime_type = mime_type;
            }
            input.attrs_json = attrs_json;
            input.tags = tags;
            input.status = status;
            input.sensitivity = sensitivity;

            let dir = dir_for_scope(&paths, scope)?;
            let store = AssetStore::open(&dir, scope)?;
            if upsert || upsert_attr.is_some() {
                let policy = match upsert_attr.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    Some(key) => UpsertMatchPolicy::ByKindAndAttr {
                        key: key.to_owned(),
                    },
                    None => UpsertMatchPolicy::ByKindAndTitle,
                };
                let res = store.upsert(input, &policy)?;
                Ok(json!({
                    "asset": asset_json_with_path(&res.record, &store),
                    "created": res.created,
                    "store_dir": dir,
                }))
            } else {
                let created = store.put(input)?;
                Ok(json!({
                    "asset": asset_json_with_path(&created, &store),
                    "store_dir": dir,
                }))
            }
        }
        AssetCommand::Update(boxed) => {
            let AssetUpdateArgs {
                asset_id,
                scope: scope_raw,
                kind: kind_raw,
                title,
                summary,
                content,
                mime_type,
                attrs,
                tags,
                status,
                sensitivity: sens_raw,
            } = *boxed;
            let scope = AssetScope::parse_strict(&scope_raw)?;
            let kind = kind_raw
                .as_deref()
                .map(AssetKind::parse_strict)
                .transpose()?;
            let sensitivity = sens_raw
                .as_deref()
                .map(Sensitivity::parse_strict)
                .transpose()?;
            if sensitivity == Some(Sensitivity::Secret) && scope != AssetScope::Session {
                bail!(
                    "sensitivity='secret' assets are strictly confined to 'session' scope (got '{scope}')"
                );
            }
            let attrs_json = match attrs {
                Some(raw) if !raw.trim().is_empty() => {
                    let val: Value =
                        serde_json::from_str(&raw).context("parse --attrs as JSON object")?;
                    let obj = val
                        .as_object()
                        .ok_or_else(|| anyhow::anyhow!("--attrs must be a JSON object"))?;
                    Some(obj.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
                }
                _ => None,
            };
            let dir = dir_for_scope(&paths, scope)?;
            if !AssetSpacePaths::db_path(&dir).is_file() {
                return Err(AssetError::NotFound(asset_id).into());
            }
            let store = AssetStore::open(&dir, scope)?;
            let updated = store.update(UpdateAssetInput {
                id: asset_id,
                kind,
                title,
                summary,
                inline_text: content.map(Some),
                mime_type: mime_type.map(Some),
                attrs_json,
                tags: (!tags.is_empty()).then_some(tags),
                status,
                sensitivity,
            })?;
            Ok(json!({
                "asset": asset_json_with_path(&updated, &store),
                "store_dir": dir,
            }))
        }
        AssetCommand::List {
            scope,
            kind,
            status,
            limit,
        } => {
            let kind_filter = kind.as_deref().map(AssetKind::parse_strict).transpose()?;
            let stores = open_target_scopes(&paths, &scope)?;
            let mut records: Vec<(AssetRecord, Value)> = Vec::new();
            let scopes_searched: Vec<&str> = stores.iter().map(|(s, _)| s.as_str()).collect();
            for (_sc, store) in &stores {
                for rec in store.list(kind_filter, status.as_deref(), limit)? {
                    let val = asset_json_with_path(&rec, store);
                    records.push((rec, val));
                }
            }
            records.sort_by(|a, b| {
                b.0.updated_at
                    .cmp(&a.0.updated_at)
                    .then_with(|| a.0.id.cmp(&b.0.id))
            });
            let eff_limit = if limit == 0 { 20 } else { limit.min(500) };
            records.truncate(eff_limit);
            let assets: Vec<Value> = records.into_iter().map(|(_, v)| v).collect();
            Ok(json!({
                "scopes": scopes_searched,
                "count": assets.len(),
                "assets": assets,
            }))
        }
        AssetCommand::Search {
            query,
            scope,
            kind,
            status,
            tags,
            sensitivity,
            limit,
        } => {
            let kind_filter = kind.as_deref().map(AssetKind::parse_strict).transpose()?;
            let sens_filter = sensitivity
                .as_deref()
                .map(Sensitivity::parse_strict)
                .transpose()?;
            let stores = open_target_scopes(&paths, &scope)?;
            let scopes_searched: Vec<&str> = stores.iter().map(|(s, _)| s.as_str()).collect();
            let q = AssetQuery {
                query: query.clone(),
                kind: kind_filter,
                status,
                tags,
                sensitivity: sens_filter,
                limit,
                ..Default::default()
            };
            let mut merged: Vec<(Option<f64>, AssetRecord, Value)> = Vec::new();
            for (_sc, store) in &stores {
                for hit in store.search_hits(&q)? {
                    let mut val = asset_json_with_path(&hit.asset, store);
                    if let Some(map) = val.as_object_mut() {
                        map.insert("bm25_rank".to_owned(), json!(hit.bm25_rank));
                    }
                    merged.push((hit.bm25_rank, hit.asset, val));
                }
            }
            if query.trim().is_empty() {
                merged.sort_by(|a, b| {
                    b.1.updated_at
                        .cmp(&a.1.updated_at)
                        .then_with(|| a.1.id.cmp(&b.1.id))
                });
            } else {
                merged.sort_by(|a, b| {
                    let ra = a.0.unwrap_or(0.0);
                    let rb = b.0.unwrap_or(0.0);
                    ra.total_cmp(&rb)
                        .then_with(|| b.1.updated_at.cmp(&a.1.updated_at))
                        .then_with(|| a.1.id.cmp(&b.1.id))
                });
            }
            let eff_limit = if limit == 0 { 20 } else { limit.min(500) };
            merged.truncate(eff_limit);
            let results: Vec<Value> = merged.into_iter().map(|(_, _, v)| v).collect();
            Ok(json!({
                "scopes": scopes_searched,
                "count": results.len(),
                "results": results,
            }))
        }
        AssetCommand::Show { asset_id, scope } => {
            let stores = open_target_scopes(&paths, &scope)?;
            for (_sc, store) in &stores {
                match store.get_detail(&asset_id) {
                    Ok(detail) => return Ok(serde_json::to_value(detail)?),
                    Err(AssetError::NotFound(_)) => continue,
                    Err(e) => return Err(e.into()),
                }
            }
            Err(AssetError::NotFound(asset_id).into())
        }
        AssetCommand::Link {
            src,
            rel,
            dst,
            state,
            evidence,
            note,
            scope,
        } => {
            let sc = AssetScope::parse_strict(&scope)?;
            let dir = dir_for_scope(&paths, sc)?;
            if !AssetSpacePaths::db_path(&dir).is_file() {
                bail!("no asset store found at '{}' for scope '{}'", dir.display(), sc);
            }
            let store = AssetStore::open(&dir, sc)?;
            let link = store.link(LinkAssetInput {
                src_id: src,
                rel,
                dst_id: dst,
                state: LinkState::parse_strict(&state)?,
                evidence_asset_id: evidence,
                note,
            })?;
            Ok(serde_json::to_value(link)?)
        }
        AssetCommand::Unlink { link_id, scope } => {
            let sc = AssetScope::parse_strict(&scope)?;
            let dir = dir_for_scope(&paths, sc)?;
            if !AssetSpacePaths::db_path(&dir).is_file() {
                return Err(AssetError::NotFound(link_id).into());
            }
            let store = AssetStore::open(&dir, sc)?;
            store.delete_link(&link_id)?;
            Ok(json!({
                "unlinked": true,
                "link_id": link_id,
                "scope": sc,
            }))
        }
        AssetCommand::Matrix {
            src_kind,
            dst_kind,
            rel,
            state,
            include_unlinked,
            scope,
        } => {
            let stores = open_target_scopes(&paths, &scope)?;
            let query = AssetMatrixQuery {
                src_kind: src_kind.as_deref().map(AssetKind::parse_strict).transpose()?,
                dst_kind: dst_kind.as_deref().map(AssetKind::parse_strict).transpose()?,
                rel,
                state: state.as_deref().map(LinkState::parse_strict).transpose()?,
                include_unlinked_pairs: include_unlinked,
            };
            let mut summary = AssetMatrixSummary::default();
            let mut rows = Vec::new();
            let mut missing_pairs = Vec::new();
            let scopes_searched: Vec<&str> = stores.iter().map(|(s, _)| s.as_str()).collect();
            for (sc, store) in &stores {
                let res = store.matrix(&query)?;
                summary.discovered += res.summary.discovered;
                summary.untested += res.summary.untested;
                summary.verified += res.summary.verified;
                summary.failed += res.summary.failed;
                summary.obsolete += res.summary.obsolete;
                summary.total_links += res.summary.total_links;
                for row in res.rows {
                    let mut v = serde_json::to_value(row)?;
                    if let Some(m) = v.as_object_mut() {
                        m.insert("scope".to_owned(), json!(sc));
                    }
                    rows.push(v);
                }
                for missing in res.missing_pairs {
                    let mut v = serde_json::to_value(missing)?;
                    if let Some(m) = v.as_object_mut() {
                        m.insert("scope".to_owned(), json!(sc));
                    }
                    missing_pairs.push(v);
                }
            }
            Ok(json!({
                "scopes": scopes_searched,
                "summary": summary,
                "rows": rows,
                "missing_pairs": missing_pairs,
            }))
        }
        AssetCommand::Graph {
            root,
            direction,
            max_depth,
            max_nodes,
            kind,
            rel,
            states,
            exclude_states,
            scope,
        } => {
            let sc = AssetScope::parse_strict(&scope)?;
            let dir = dir_for_scope(&paths, sc)?;
            if !AssetSpacePaths::db_path(&dir).is_file() {
                if let Some(root_id) = root.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    return Err(AssetError::NotFound(root_id.to_owned()).into());
                }
                return Ok(json!({
                    "scope": sc,
                    "root_id": null,
                    "truncated": false,
                    "summary": AssetMatrixSummary::default(),
                    "nodes": [],
                    "edges": [],
                }));
            }
            let store = AssetStore::open(&dir, sc)?;
            let parsed_states: Vec<LinkState> = states
                .iter()
                .map(|s| LinkState::parse_strict(s))
                .collect::<Result<_, _>>()?;
            let parsed_excl: Vec<LinkState> = exclude_states
                .iter()
                .map(|s| LinkState::parse_strict(s))
                .collect::<Result<_, _>>()?;
            let res = store.graph(&AssetGraphQuery {
                root_id: root,
                direction: AssetGraphDirection::parse_strict(&direction)?,
                max_depth,
                max_nodes,
                kind: kind.as_deref().map(AssetKind::parse_strict).transpose()?,
                rel,
                states: parsed_states,
                exclude_states: parsed_excl,
            })?;
            Ok(json!({
                "scope": sc,
                "root_id": res.root_id,
                "truncated": res.truncated,
                "summary": res.summary,
                "nodes": res.nodes,
                "edges": res.edges,
            }))
        }
        AssetCommand::Path {
            from,
            to,
            direction,
            max_depth,
            rels,
            states,
            exclude_states,
            scope,
        } => {
            let sc = AssetScope::parse_strict(&scope)?;
            let dir = dir_for_scope(&paths, sc)?;
            if !AssetSpacePaths::db_path(&dir).is_file() {
                return Err(AssetError::NotFound(from).into());
            }
            let store = AssetStore::open(&dir, sc)?;
            let mut query = AssetPathQuery::new(from, to);
            query.direction = AssetGraphDirection::parse_strict(&direction)?;
            query.max_depth = max_depth;
            query.rels = rels;
            query.states = states
                .iter()
                .map(|s| LinkState::parse_strict(s))
                .collect::<Result<_, _>>()?;
            query.exclude_states = exclude_states
                .iter()
                .map(|s| LinkState::parse_strict(s))
                .collect::<Result<_, _>>()?;
            let res = store.shortest_path(&query)?;
            Ok(serde_json::to_value(res)?)
        }
        AssetCommand::Promote {
            asset_id,
            from,
            to,
            facts_dir,
        } => {
            let from_scope = AssetScope::parse_strict(&from)?;
            let from_dir = dir_for_scope(&paths, from_scope)?;
            if !AssetSpacePaths::db_path(&from_dir).is_file() {
                return Err(AssetError::NotFound(asset_id).into());
            }
            let source_store = AssetStore::open(&from_dir, from_scope)?;

            if to.trim().eq_ignore_ascii_case("fact_cloud") {
                // Hard Rust gate BEFORE opening FactStore / touching facts.db.
                let export = source_store.export_for_fact_cloud(&asset_id)?;
                let resolved_facts_dir = super::fact_cmd::resolve_facts_dir(facts_dir.as_deref());
                let fact_store = FactStore::open_dir(&resolved_facts_dir)?;
                let claim = if !export.summary.trim().is_empty() {
                    export.summary.clone()
                } else if let Some(ref txt) = export.inline_text {
                    let clipped: String = txt.trim().chars().take(512).collect();
                    if clipped.is_empty() {
                        format!("Promoted {} asset '{}'", export.kind, export.title)
                    } else {
                        clipped
                    }
                } else {
                    format!("Promoted {} asset '{}'", export.kind, export.title)
                };
                let locator = export
                    .resolved_local_path
                    .as_ref()
                    .map(|p| p.to_string_lossy().into_owned())
                    .or_else(|| {
                        export
                            .blob_sha256
                            .as_ref()
                            .map(|sha| format!("asset-blob://{sha}"))
                    })
                    .unwrap_or_else(|| format!("asset://{}", export.asset_id));
                let mut ext = BTreeMap::new();
                ext.insert("asset_id".to_owned(), json!(export.asset_id));
                ext.insert("asset_scope".to_owned(), json!(export.scope));
                ext.insert("asset_kind".to_owned(), json!(export.kind));
                if !export.attrs_json.is_empty() {
                    ext.insert("asset_attrs".to_owned(), json!(export.attrs_json));
                }
                let (fact, notes) = fact_store.record_fact(NewFactInput {
                    vault: "global".to_owned(),
                    visibility: Visibility::Private,
                    kind: FactKind::Observation,
                    title: export.title,
                    claim,
                    excerpt: export
                        .inline_text
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(|s| s.chars().take(4096).collect()),
                    surface: format!("asset::{}::{}", export.kind, export.asset_id),
                    dimension: AnalysisAspect::StructureAndSurface,
                    sub_anchors: Vec::new(),
                    scope: ScopeSpec::default(),
                    testability: Testability::TestableNow,
                    requested_status: None,
                    lifecycle: None,
                    closure_proof: None,
                    tested_scope: None,
                    untested_gap: None,
                    outcome_class: OutcomeClass::TargetBehavior,
                    wait_condition: None,
                    skill_refs: Vec::new(),
                    tags: export.tags,
                    origin: OriginRef::human("cli"),
                    evidence: vec![NewEvidenceInput {
                        relation: EvidenceRelation::Supports,
                        evidence_kind: EvidenceKind::HumanReview,
                        locator,
                        content_sha256: export.blob_sha256,
                        summary: format!("Promoted via CLI from Asset Space scope '{}'", export.scope),
                        upstream_lineage_key: Some(export.asset_id),
                        ext: BTreeMap::new(),
                    }],
                    host_verified_evidence: false,
                    source_bundle_id: None,
                    ext,
                })?;
                return Ok(json!({
                    "promoted": true,
                    "source_asset_id": asset_id,
                    "source_scope": from_scope,
                    "target_scope": "fact_cloud",
                    "facts_dir": resolved_facts_dir,
                    "fact": fact,
                    "notes": notes,
                }));
            }

            let to_scope = AssetScope::parse_strict(&to)?;
            let existing = source_store.get(&asset_id)?;
            if existing.sensitivity == Sensitivity::Secret {
                return Err(AssetError::SecretPromotionForbidden {
                    asset_id: existing.id,
                    target: to_scope.as_str().to_owned(),
                }
                .into());
            }
            if !from_scope.can_promote_to(to_scope) {
                return Err(AssetError::ScopeViolation(format!(
                    "cannot promote asset '{}' from scope '{}' to '{}'",
                    existing.id, from_scope, to_scope
                ))
                .into());
            }

            let to_dir = dir_for_scope(&paths, to_scope)?;
            let target_store = AssetStore::open(&to_dir, to_scope)?;
            let promoted = source_store.promote_to(&asset_id, &target_store)?;
            Ok(json!({
                "promoted": true,
                "source_asset_id": asset_id,
                "source_scope": from_scope,
                "target_scope": to_scope,
                "asset": asset_json_with_path(&promoted, &target_store),
            }))
        }
        AssetCommand::Delete { asset_id, scope } => {
            let sc = AssetScope::parse_strict(&scope)?;
            let dir = dir_for_scope(&paths, sc)?;
            if !AssetSpacePaths::db_path(&dir).is_file() {
                return Err(AssetError::NotFound(asset_id).into());
            }
            let store = AssetStore::open(&dir, sc)?;
            store.delete(&asset_id)?;
            Ok(json!({
                "deleted": true,
                "asset_id": asset_id,
                "scope": sc,
            }))
        }
        AssetCommand::Import(boxed) => {
            let AssetImportArgs {
                file,
                scope: scope_raw,
                format: fmt_raw,
                template,
                kind: kind_raw,
                title_col,
                subtype,
                dedup_attr,
                tags,
            } = *boxed;
            let scope = AssetScope::parse_strict(&scope_raw)?;
            let fmt = StructuredFormat::parse_strict(&fmt_raw)?;
            let resolved_file = resolve_input_file_path(&file, &workdir);
            let table = parse_structured_file(&resolved_file, fmt)
                .with_context(|| format!("parse structured file '{}'", resolved_file.display()))?;

            let spec = if let Some(tpl_path) = template {
                let resolved_tpl = resolve_input_file_path(&tpl_path, &workdir);
                let raw_tpl = std::fs::read_to_string(&resolved_tpl)
                    .with_context(|| format!("read template '{}'", resolved_tpl.display()))?;
                serde_json::from_str::<StructuredImportSpec>(&raw_tpl)
                    .with_context(|| format!("parse template '{}'", resolved_tpl.display()))?
            } else {
                let kind = AssetKind::parse_strict(&kind_raw)?;
                let col = title_col
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned)
                    .or_else(|| table.columns.first().cloned())
                    .ok_or_else(|| {
                        anyhow::anyhow!("structured input has no columns; pass --title-col or --template")
                    })?;
                StructuredImportSpec::simple_table(kind, col, subtype, dedup_attr, Vec::new(), tags)
            };

            let dir = dir_for_scope(&paths, scope)?;
            let store = AssetStore::open(&dir, scope)?;
            let report = store.import_structured_table(&table, &spec)?;
            Ok(json!({
                "scope": scope,
                "store_dir": dir,
                "columns": table.columns,
                "report": report,
            }))
        }
        AssetCommand::Export(boxed) => {
            let AssetExportArgs {
                out,
                scope: scope_raw,
                format: fmt_raw,
                kind: kind_raw,
                attrs,
                tags,
                root,
                max_depth,
                columns,
                include_secrets,
            } = *boxed;
            let kind_filter = kind_raw
                .as_deref()
                .map(AssetKind::parse_strict)
                .transpose()?;
            let mut attr_filters = BTreeMap::new();
            for pair in attrs {
                let Some((k, v)) = pair.split_once('=') else {
                    bail!("--attr must be formatted as key=value (got '{pair}')");
                };
                attr_filters.insert(k.trim().to_owned(), v.trim().to_owned());
            }
            let stores = open_target_scopes(&paths, &scope_raw)?;
            let mut records: Vec<AssetRecord> = Vec::new();
            let q = AssetQuery {
                kind: kind_filter,
                tags,
                attr_filters,
                limit: 5000,
                ..Default::default()
            };
            for (_sc, store) in &stores {
                let mut matched = store.search(&q)?;
                if let Some(root_id) = root.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    match store.graph(&AssetGraphQuery {
                        root_id: Some(root_id.to_owned()),
                        direction: AssetGraphDirection::Both,
                        max_depth,
                        max_nodes: 512,
                        ..Default::default()
                    }) {
                        Ok(g) => {
                            let ids: std::collections::HashSet<String> =
                                g.nodes.into_iter().map(|n| n.id).collect();
                            matched.retain(|r| ids.contains(&r.id));
                        }
                        Err(AssetError::NotFound(_)) => continue,
                        Err(err) => return Err(err.into()),
                    }
                }
                records.extend(matched);
            }
            let fmt_lower = fmt_raw.trim().to_ascii_lowercase();
            let (payload, skipped_secrets) = match fmt_lower.as_str() {
                "csv" => export_records_csv(&records, &columns, include_secrets),
                "jsonl" | "ndjson" => export_records_jsonl(&records, include_secrets),
                other => bail!("unsupported export format '{other}' (expected csv or jsonl)"),
            };
            let dest = if out.is_absolute() {
                out
            } else {
                workdir.join(out)
            };
            if let Some(parent) = dest.parent()
                && !parent.as_os_str().is_empty()
            {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(&dest, payload)?;
            let exported_count = records.len().saturating_sub(skipped_secrets);
            Ok(json!({
                "out": dest,
                "format": fmt_lower,
                "exported": exported_count,
                "skipped_secrets": skipped_secrets,
            }))
        }
    }
}
