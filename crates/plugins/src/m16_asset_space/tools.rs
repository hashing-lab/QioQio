//! Lean flat-parameter LLM tools for `M16` (`m16_asset_space`).
//!
//! Mounts exactly 2 tools:
//! - `asset_write` (`put | update | link | promote | delete`)
//! - `asset_search` (`query | get | links | matrix | graph | path`)
//!
//! Resolves scope store paths dynamically per call from `ToolContext::env` FIRST so concurrent
//! subagents remain isolated by `QIOQIO_ASSET_SESSION_DIR` / `QIOQIO_ASSETS_PROJECT_DIR` /
//! `QIOQIO_ASSETS_GLOBAL_DIR`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex};

use async_trait::async_trait;
use qioqio_assets::{
    AssetDetail, AssetError, AssetGraphDirection, AssetGraphQuery, AssetKind,
    AssetMatrixMissingPair, AssetMatrixQuery, AssetMatrixResult, AssetMatrixRow,
    AssetMatrixSummary, AssetPathQuery, AssetQuery, AssetRecord, AssetScope, AssetStore,
    AssetStoreConfig, FactCloudExportRecord, LinkAssetInput, LinkState, NewAssetInput, Sensitivity,
    StorageMode, UpdateAssetInput,
};
use qioqio_core::{CoreResult, Tool, ToolContext, ToolOutput, ToolSpec};
use qioqio_facts::{
    AnalysisAspect, EvidenceKind, EvidenceRelation, FactKind, FactStore, NewEvidenceInput,
    NewFactInput, OriginRef, OutcomeClass, ScopeSpec, Testability, Visibility,
};
use serde_json::{Value, json};

use crate::m10_safety_guard::Redactor;

use super::{
    AssetSpaceConfig, check_untrusted_containment, open_or_get_cached_store, resolve_facts_dir,
    resolve_scope_dir,
};

pub const MAX_INLINE_PREVIEW_CHARS: usize = 2048;
pub const MAX_SUMMARY_PREVIEW_CHARS: usize = 512;

#[derive(Clone)]
pub(crate) struct AssetToolShared {
    pub config: AssetSpaceConfig,
    pub stores: Arc<StdMutex<BTreeMap<(PathBuf, AssetScope), AssetStore>>>,
    pub redactor: Arc<Redactor>,
}

impl AssetToolShared {
    fn store_config(&self) -> AssetStoreConfig {
        AssetStoreConfig {
            max_blob_bytes: self.config.max_blob_bytes,
            allowed_external_roots: self.config.allowed_external_roots.clone(),
        }
    }

    fn resolve_dir(&self, scope: AssetScope, ctx: &ToolContext) -> Option<PathBuf> {
        resolve_scope_dir(&self.config, scope, &ctx.env, &ctx.workspace_root)
    }

    fn open_scope_store(
        &self,
        scope: AssetScope,
        ctx: &ToolContext,
        create_if_missing: bool,
    ) -> Result<Option<AssetStore>, String> {
        let Some(dir) = self.resolve_dir(scope, ctx) else {
            return Ok(None);
        };
        check_untrusted_containment(
            self.config.untrusted_repo,
            &dir,
            &ctx.workspace_root,
            &ctx.work_dir,
        )?;
        open_or_get_cached_store(
            &self.stores,
            &dir,
            scope,
            &self.store_config(),
            create_if_missing,
        )
    }

    fn open_required_scope_store(
        &self,
        scope: AssetScope,
        ctx: &ToolContext,
        create_if_missing: bool,
    ) -> Result<AssetStore, String> {
        let Some(dir) = self.resolve_dir(scope, ctx) else {
            let configured: Vec<&str> = [AssetScope::Session, AssetScope::Project, AssetScope::Global]
                .into_iter()
                .filter(|s| self.resolve_dir(*s, ctx).is_some())
                .map(AssetScope::as_str)
                .collect();
            let hint = if configured.is_empty() {
                String::new()
            } else {
                format!("; configured scopes: [{}] — retry with one of those", configured.join(", "))
            };
            return Err(format!(
                "asset scope '{}' is not configured (set {} or configure m16_asset_space){hint}",
                scope,
                env_var_for_scope(scope)
            ));
        };
        check_untrusted_containment(
            self.config.untrusted_repo,
            &dir,
            &ctx.workspace_root,
            &ctx.work_dir,
        )?;
        match open_or_get_cached_store(
            &self.stores,
            &dir,
            scope,
            &self.store_config(),
            create_if_missing,
        )? {
            Some(store) => Ok(store),
            None => Err(format!(
                "no asset store exists yet for scope '{}' at '{}'",
                scope,
                dir.display()
            )),
        }
    }

    fn open_all_existing_stores(
        &self,
        ctx: &ToolContext,
    ) -> Result<Vec<(AssetScope, AssetStore)>, String> {
        let mut out = Vec::new();
        let mut blocked_err: Option<String> = None;
        for scope in [AssetScope::Session, AssetScope::Project, AssetScope::Global] {
            match self.open_scope_store(scope, ctx, false) {
                Ok(Some(store)) => out.push((scope, store)),
                Ok(None) => {}
                Err(err) => {
                    if blocked_err.is_none() {
                        blocked_err = Some(err);
                    }
                }
            }
        }
        if out.is_empty()
            && let Some(err) = blocked_err
        {
            return Err(err);
        }
        Ok(out)
    }

    async fn redact(&self, text: &str) -> String {
        self.redactor.redact_str(text).await
    }

    async fn redact_tags(&self, tags: Vec<String>) -> Vec<String> {
        let mut out = Vec::with_capacity(tags.len());
        for tag in tags {
            out.push(self.redact(&tag).await);
        }
        out
    }

    async fn redact_json_value(&self, val: Value) -> Value {
        match val {
            Value::String(s) => Value::String(self.redact(&s).await),
            Value::Array(arr) => {
                let mut out = Vec::with_capacity(arr.len());
                for item in arr {
                    out.push(Box::pin(self.redact_json_value(item)).await);
                }
                Value::Array(out)
            }
            Value::Object(map) => {
                let mut out = serde_json::Map::with_capacity(map.len());
                for (k, v) in map {
                    out.insert(k, Box::pin(self.redact_json_value(v)).await);
                }
                Value::Object(out)
            }
            other => other,
        }
    }

    async fn redact_attrs(
        &self,
        attrs: BTreeMap<String, Value>,
    ) -> BTreeMap<String, Value> {
        let mut out = BTreeMap::new();
        for (k, v) in attrs {
            out.insert(k, self.redact_json_value(v).await);
        }
        out
    }

    fn origin_from_ctx(&self, ctx: &ToolContext) -> OriginRef {
        let model = ctx
            .env
            .get("QIOQIO_MODEL")
            .cloned()
            .unwrap_or_default();
        let role = ctx
            .env
            .get("QIOQIO_ROLE")
            .cloned()
            .unwrap_or_else(|| "agent".to_owned());
        OriginRef::agent(model, role, ctx.session_id.to_string(), ctx.agent_id.to_string())
    }
}

fn env_var_for_scope(scope: AssetScope) -> &'static str {
    match scope {
        AssetScope::Session => "QIOQIO_ASSET_SESSION_DIR",
        AssetScope::Project => "QIOQIO_ASSETS_PROJECT_DIR",
        AssetScope::Global => "QIOQIO_ASSETS_GLOBAL_DIR",
    }
}

fn opt_str(args: &Value, key: &str) -> Option<String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

fn opt_str_vec(args: &Value, key: &str) -> Vec<String> {
    args.get(key)
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn opt_attrs_map(args: &Value, key: &str) -> Result<Option<BTreeMap<String, Value>>, String> {
    let Some(val) = args.get(key) else {
        return Ok(None);
    };
    if val.is_null() {
        return Ok(None);
    }
    let obj = val
        .as_object()
        .ok_or_else(|| format!("parameter '{key}' must be a JSON object"))?;
    Ok(Some(
        obj.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
    ))
}

fn build_object_schema(
    props: BTreeMap<String, Value>,
    required: &[&str],
) -> BTreeMap<String, Value> {
    let mut properties = serde_json::Map::new();
    for (k, v) in props {
        properties.insert(k, v);
    }
    let mut schema = BTreeMap::new();
    schema.insert("type".to_owned(), json!("object"));
    schema.insert("properties".to_owned(), Value::Object(properties));
    if !required.is_empty() {
        schema.insert("required".to_owned(), json!(required));
    }
    schema
}

fn clip_chars(text: &str, max_chars: usize) -> (String, bool) {
    let mut iter = text.chars();
    let clipped: String = iter.by_ref().take(max_chars).collect();
    let truncated = iter.next().is_some();
    (clipped, truncated)
}

fn resolve_tool_path(raw: &str, work_dir: &Path) -> PathBuf {
    let p = PathBuf::from(raw);
    if p.is_absolute() {
        p
    } else {
        work_dir.join(p)
    }
}

fn progressive_record_json(
    record: &AssetRecord,
    store: &AssetStore,
    bm25_rank: Option<f64>,
    max_summary_chars: usize,
) -> Value {
    let (summary, summary_truncated) = clip_chars(&record.summary, max_summary_chars);
    let (inline_preview, inline_truncated) = match record.inline_text.as_deref() {
        Some(text) => {
            let (preview, cut) = clip_chars(text, MAX_INLINE_PREVIEW_CHARS);
            (Some(preview), cut)
        }
        None => (None, false),
    };
    let local_path = store
        .resolved_local_path(record)
        .map(|p| p.to_string_lossy().into_owned());
    let mut obj = json!({
        "asset_id": record.id,
        "scope": record.scope,
        "kind": record.kind,
        "title": record.title,
        "summary": summary,
        "storage_mode": record.storage_mode,
        "mime_type": record.mime_type,
        "size_bytes": record.size_bytes,
        "sensitivity": record.sensitivity,
        "status": record.status,
        "attrs": record.attrs_json,
        "tags": record.tags,
        "local_path": local_path,
        "inline_preview": inline_preview,
        "updated_at": record.updated_at,
    });
    if let Some(map) = obj.as_object_mut() {
        if summary_truncated {
            map.insert("summary_truncated".to_owned(), json!(true));
        }
        if inline_truncated {
            map.insert("inline_truncated".to_owned(), json!(true));
        }
        if let Some(rank) = bm25_rank {
            map.insert("bm25_rank".to_owned(), json!(rank));
        }
    }
    obj
}

fn progressive_detail_json(detail: &AssetDetail, store: &AssetStore) -> Value {
    let mut base = progressive_record_json(&detail.asset, store, None, 1024);
    if let Some(map) = base.as_object_mut() {
        if let Some(lp) = &detail.resolved_local_path {
            map.insert(
                "local_path".to_owned(),
                json!(lp.to_string_lossy().into_owned()),
            );
        }
        map.insert("created_at".to_owned(), json!(detail.asset.created_at));
        map.insert("outbound_links".to_owned(), json!(detail.outbound_links));
        map.insert("inbound_links".to_owned(), json!(detail.inbound_links));
    }
    base
}

fn build_fact_from_export(
    export: FactCloudExportRecord,
    origin: OriginRef,
    write_vault: &str,
) -> NewFactInput {
    let claim = if !export.summary.trim().is_empty() {
        export.summary.clone()
    } else if let Some(ref text) = export.inline_text {
        let (preview, _) = clip_chars(text.trim(), 512);
        if preview.is_empty() {
            format!("Promoted {} asset '{}'", export.kind, export.title)
        } else {
            preview
        }
    } else {
        format!("Promoted {} asset '{}'", export.kind, export.title)
    };

    let excerpt = export
        .inline_text
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| clip_chars(s, 4096).0);

    let mut evidence = Vec::new();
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

    evidence.push(NewEvidenceInput {
        relation: EvidenceRelation::Supports,
        evidence_kind: EvidenceKind::RuntimeTrace,
        locator,
        content_sha256: export.blob_sha256.clone(),
        summary: format!(
            "Promoted from Asset Space scope '{}' (kind={}, size_bytes={})",
            export.scope, export.kind, export.size_bytes
        ),
        upstream_lineage_key: Some(export.asset_id.clone()),
        ext: BTreeMap::new(),
    });

    let mut ext = BTreeMap::new();
    ext.insert("asset_id".to_owned(), json!(export.asset_id));
    ext.insert("asset_scope".to_owned(), json!(export.scope));
    ext.insert("asset_kind".to_owned(), json!(export.kind));
    if !export.attrs_json.is_empty() {
        ext.insert("asset_attrs".to_owned(), json!(export.attrs_json));
    }

    let effective_vault = if write_vault.trim().is_empty() {
        "global".to_owned()
    } else {
        write_vault.trim().to_owned()
    };

    NewFactInput {
        vault: effective_vault,
        visibility: Visibility::Private,
        kind: FactKind::Observation,
        title: export.title,
        claim,
        excerpt,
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
        origin,
        evidence,
        host_verified_evidence: false,
        source_bundle_id: None,
        ext,
    }
}

pub struct AssetWriteTool {
    shared: AssetToolShared,
}

impl AssetWriteTool {
    pub(crate) fn new(shared: AssetToolShared) -> Self {
        Self { shared }
    }
}

#[async_trait]
impl Tool for AssetWriteTool {
    fn spec(&self) -> ToolSpec {
        let mut params = BTreeMap::new();
        params.insert(
            "action".to_owned(),
            json!({
                "type": "string",
                "enum": ["put", "update", "link", "unlink", "promote", "delete"],
                "description": "Write operation to perform"
            }),
        );
        params.insert(
            "scope".to_owned(),
            json!({
                "type": "string",
                "enum": ["session", "project", "global"],
                "description": "Target Asset Space scope (default: session)"
            }),
        );
        params.insert(
            "asset_id".to_owned(),
            json!({"type": "string", "description": "Asset UUID for update, promote, or delete"}),
        );
        params.insert(
            "kind".to_owned(),
            json!({
                "type": "string",
                "enum": ["file", "image", "document", "snippet", "note", "entity"],
                "description": "Asset kind for put"
            }),
        );
        params.insert("title".to_owned(), json!({"type": "string"}));
        params.insert("summary".to_owned(), json!({"type": "string"}));
        params.insert(
            "storage_mode".to_owned(),
            json!({
                "type": "string",
                "enum": ["managed_blob", "external_ref", "inline"],
                "description": "Storage backing mode (auto-inferred if omitted)"
            }),
        );
        params.insert(
            "copy_blob".to_owned(),
            json!({
                "type": "boolean",
                "description": "When source_path is provided without storage_mode: true -> managed_blob (default), false -> external_ref"
            }),
        );
        params.insert("source_path".to_owned(), json!({"type": "string"}));
        params.insert("external_path".to_owned(), json!({"type": "string"}));
        params.insert(
            "content".to_owned(),
            json!({"type": "string", "description": "Inline text or text blob content"}),
        );
        params.insert("mime_type".to_owned(), json!({"type": "string"}));
        params.insert(
            "attrs".to_owned(),
            json!({"type": "object", "description": "Structured key-value metadata attributes"}),
        );
        params.insert(
            "tags".to_owned(),
            json!({"type": "array", "items": {"type": "string"}}),
        );
        params.insert("status".to_owned(), json!({"type": "string"}));
        params.insert(
            "sensitivity".to_owned(),
            json!({
                "type": "string",
                "enum": ["normal", "secret"],
                "description": "Sensitivity boundary: 'secret' is confined to session scope and blocked from promote"
            }),
        );
        params.insert("src_id".to_owned(), json!({"type": "string"}));
        params.insert("rel".to_owned(), json!({"type": "string"}));
        params.insert("dst_id".to_owned(), json!({"type": "string"}));
        params.insert("link_id".to_owned(), json!({"type": "string", "description": "Link ID for action='unlink'"}));
        params.insert(
            "link_state".to_owned(),
            json!({
                "type": "string",
                "enum": ["discovered", "untested", "verified", "failed", "obsolete"]
            }),
        );
        params.insert("evidence_asset_id".to_owned(), json!({"type": "string"}));
        params.insert("note".to_owned(), json!({"type": "string"}));
        params.insert(
            "target_scope".to_owned(),
            json!({
                "type": "string",
                "enum": ["project", "global", "fact_cloud"],
                "description": "Destination for action='promote'"
            }),
        );
        ToolSpec::new(
            "asset_write",
            "Create, update, link, unlink, promote, or delete assets in the 3-layer scoped Asset Space (`session`, `project`, `global`). Secret assets are strictly confined to `session` scope and blocked from promotion.",
            build_object_schema(params, &["action"]),
        )
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        let Some(action) = opt_str(&args, "action") else {
            return Ok(ToolOutput::err("missing required parameter 'action'"));
        };
        let scope_raw = opt_str(&args, "scope").unwrap_or_else(|| "session".to_owned());
        let scope = match AssetScope::parse_strict(&scope_raw) {
            Ok(s) => s,
            Err(e) => return Ok(ToolOutput::err(e.to_string())),
        };

        match action.to_ascii_lowercase().as_str() {
            "put" => self.exec_put(&args, scope, ctx).await,
            "update" => self.exec_update(&args, scope, ctx).await,
            "link" => self.exec_link(&args, scope, ctx).await,
            "unlink" => self.exec_unlink(&args, scope, ctx),
            "promote" => self.exec_promote(&args, scope, ctx).await,
            "delete" => self.exec_delete(&args, scope, ctx),
            other => Ok(ToolOutput::err(format!("unsupported action '{other}'"))),
        }
    }
}

impl AssetWriteTool {
    async fn exec_put(
        &self,
        args: &Value,
        scope: AssetScope,
        ctx: &ToolContext,
    ) -> CoreResult<ToolOutput> {
        let Some(kind_raw) = opt_str(args, "kind") else {
            return Ok(ToolOutput::err("put requires 'kind'"));
        };
        let kind = match AssetKind::parse_strict(&kind_raw) {
            Ok(k) => k,
            Err(e) => return Ok(ToolOutput::err(e.to_string())),
        };
        let Some(title_raw) = opt_str(args, "title") else {
            return Ok(ToolOutput::err("put requires 'title'"));
        };
        let sensitivity = match opt_str(args, "sensitivity") {
            Some(s) => match Sensitivity::parse_strict(&s) {
                Ok(val) => val,
                Err(e) => return Ok(ToolOutput::err(e.to_string())),
            },
            None => Sensitivity::Normal,
        };
        if sensitivity == Sensitivity::Secret && scope != AssetScope::Session {
            return Ok(ToolOutput::err(format!(
                "sensitivity='secret' assets are strictly confined to 'session' scope (got '{scope}')"
            )));
        }

        let source_path_raw = opt_str(args, "source_path");
        let external_path_raw = opt_str(args, "external_path");
        let content_raw = args
            .get("content")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned);
        let copy_blob = args.get("copy_blob").and_then(Value::as_bool);

        let attrs_json = match opt_attrs_map(args, "attrs") {
            Ok(Some(m)) => m,
            Ok(None) => BTreeMap::new(),
            Err(e) => return Ok(ToolOutput::err(e)),
        };
        let raw_summary = opt_str(args, "summary").unwrap_or_default();

        let storage_mode = match opt_str(args, "storage_mode") {
            Some(raw) => match StorageMode::parse_strict(&raw) {
                Ok(m) => m,
                Err(e) => return Ok(ToolOutput::err(e.to_string())),
            },
            None => {
                if source_path_raw.is_some() {
                    if copy_blob == Some(false) {
                        StorageMode::ExternalRef
                    } else {
                        StorageMode::ManagedBlob
                    }
                } else if external_path_raw.is_some() {
                    if copy_blob == Some(true) {
                        StorageMode::ManagedBlob
                    } else {
                        StorageMode::ExternalRef
                    }
                } else if content_raw.is_some()
                    || !raw_summary.trim().is_empty()
                    || !attrs_json.is_empty()
                {
                    StorageMode::Inline
                } else {
                    return Ok(ToolOutput::err(
                        "put could not infer storage_mode: provide source_path, external_path, content, summary, or attrs",
                    ));
                }
            }
        };

        let store = match self.shared.open_required_scope_store(scope, ctx, true) {
            Ok(s) => s,
            Err(e) => return Ok(ToolOutput::err(e)),
        };

        let raw_tags = opt_str_vec(args, "tags");
        let (title, summary, tags, attrs_json, content_redacted) =
            if sensitivity == Sensitivity::Secret {
                (title_raw, raw_summary, raw_tags, attrs_json, content_raw)
            } else {
                let c_red = match content_raw {
                    Some(txt) => Some(self.shared.redact(&txt).await),
                    None => None,
                };
                (
                    self.shared.redact(&title_raw).await,
                    self.shared.redact(&raw_summary).await,
                    self.shared.redact_tags(raw_tags).await,
                    self.shared.redact_attrs(attrs_json).await,
                    c_red,
                )
            };

        let check_source_allowed = |resolved: &Path| -> Result<PathBuf, String> {
            let canon = std::fs::canonicalize(resolved)
                .map_err(|e| format!("cannot resolve path '{}': {e}", resolved.display()))?;
            let canon_ws = std::fs::canonicalize(&ctx.workspace_root)
                .unwrap_or_else(|_| ctx.workspace_root.clone());
            if canon.starts_with(&canon_ws) {
                return Ok(canon);
            }
            if let Some(ref roots) = self.shared.config.allowed_external_roots {
                for root in roots {
                    if let Ok(canon_root) = std::fs::canonicalize(root)
                        && canon.starts_with(&canon_root)
                    {
                        return Ok(canon);
                    }
                }
            }
            Err(format!(
                "path '{}' is outside workspace root '{}' and allowed_external_roots",
                canon.display(),
                canon_ws.display()
            ))
        };

        let max_redact_bytes = self.shared.config.max_blob_bytes.min(4 * 1024 * 1024);
        let (source_bytes, source_path, external_path, inline_text) = match storage_mode {
            StorageMode::ManagedBlob => {
                if let Some(raw_p) = source_path_raw.as_ref().or(external_path_raw.as_ref()) {
                    let resolved = resolve_tool_path(raw_p, &ctx.work_dir);
                    let canon = match check_source_allowed(&resolved) {
                        Ok(c) => c,
                        Err(e) => return Ok(ToolOutput::err(e)),
                    };
                    if sensitivity != Sensitivity::Secret
                        && std::fs::metadata(&canon)
                            .is_ok_and(|m| m.is_file() && m.len() <= max_redact_bytes)
                        && let Ok(raw_bytes) = std::fs::read(&canon)
                        && let Ok(txt) = String::from_utf8(raw_bytes)
                    {
                        let redacted = self.shared.redact(&txt).await;
                        (Some(redacted.into_bytes()), None, None, content_redacted)
                    } else {
                        (None, Some(canon), None, content_redacted)
                    }
                } else if let Some(txt) = content_redacted {
                    (Some(txt.into_bytes()), None, None, None)
                } else {
                    return Ok(ToolOutput::err(
                        "managed_blob requires source_path, external_path, or content",
                    ));
                }
            }
            StorageMode::ExternalRef => {
                let raw_path = external_path_raw.or(source_path_raw);
                let Some(rp) = raw_path else {
                    return Ok(ToolOutput::err(
                        "external_ref requires external_path or source_path",
                    ));
                };
                let resolved = resolve_tool_path(&rp, &ctx.work_dir);
                let canon = match check_source_allowed(&resolved) {
                    Ok(c) => c,
                    Err(e) => return Ok(ToolOutput::err(e)),
                };
                (None, None, Some(canon), content_redacted)
            }
            StorageMode::Inline => {
                let txt = if let Some(txt) = content_redacted {
                    txt
                } else if !summary.trim().is_empty() {
                    summary.clone()
                } else if !attrs_json.is_empty() {
                    serde_json::to_string(&attrs_json).unwrap_or_default()
                } else {
                    return Ok(ToolOutput::err(
                        "inline storage_mode requires 'content', 'summary', or non-empty 'attrs'",
                    ));
                };
                (None, None, None, Some(txt))
            }
        };

        let input = NewAssetInput {
            kind,
            title,
            summary,
            storage_mode,
            source_bytes,
            source_path,
            external_path,
            inline_text,
            mime_type: opt_str(args, "mime_type"),
            attrs_json,
            tags,
            status: opt_str(args, "status"),
            sensitivity,
        };

        match store.put(input) {
            Ok(rec) => Ok(ToolOutput::ok(
                serde_json::to_string_pretty(&progressive_record_json(
                    &rec,
                    &store,
                    None,
                    MAX_SUMMARY_PREVIEW_CHARS,
                ))
                .unwrap_or_default(),
            )),
            Err(e) => Ok(ToolOutput::err(e.to_string())),
        }
    }

    async fn exec_update(
        &self,
        args: &Value,
        scope: AssetScope,
        ctx: &ToolContext,
    ) -> CoreResult<ToolOutput> {
        let Some(asset_id) = opt_str(args, "asset_id") else {
            return Ok(ToolOutput::err("update requires 'asset_id'"));
        };
        let requested_sensitivity = match opt_str(args, "sensitivity") {
            Some(s) => match Sensitivity::parse_strict(&s) {
                Ok(val) => Some(val),
                Err(e) => return Ok(ToolOutput::err(e.to_string())),
            },
            None => None,
        };
        if requested_sensitivity == Some(Sensitivity::Secret) && scope != AssetScope::Session {
            return Ok(ToolOutput::err(format!(
                "sensitivity='secret' assets are strictly confined to 'session' scope (got '{scope}')"
            )));
        }

        let store = match self.shared.open_required_scope_store(scope, ctx, false) {
            Ok(s) => s,
            Err(e) => return Ok(ToolOutput::err(e)),
        };

        let existing = match store.get(&asset_id) {
            Ok(rec) => rec,
            Err(e) => return Ok(ToolOutput::err(e.to_string())),
        };
        if existing.sensitivity == Sensitivity::Secret
            && requested_sensitivity == Some(Sensitivity::Normal)
        {
            return Ok(ToolOutput::err(format!(
                "downgrading secret asset '{}' to sensitivity='normal' is strictly forbidden",
                existing.id
            )));
        }
        let eff_sensitivity = requested_sensitivity.unwrap_or(existing.sensitivity);

        let title = match opt_str(args, "title") {
            Some(t) if eff_sensitivity == Sensitivity::Secret => Some(t),
            Some(t) => Some(self.shared.redact(&t).await),
            None => None,
        };
        let summary = match args.get("summary").and_then(Value::as_str) {
            Some(s) if eff_sensitivity == Sensitivity::Secret => Some(s.to_owned()),
            Some(s) => Some(self.shared.redact(s).await),
            None => None,
        };
        let tags = if args.get("tags").is_some() {
            let raw = opt_str_vec(args, "tags");
            if eff_sensitivity == Sensitivity::Secret {
                Some(raw)
            } else {
                Some(self.shared.redact_tags(raw).await)
            }
        } else {
            None
        };
        let attrs_json = match opt_attrs_map(args, "attrs") {
            Ok(Some(m)) if eff_sensitivity != Sensitivity::Secret => {
                Some(self.shared.redact_attrs(m).await)
            }
            Ok(m) => m,
            Err(e) => return Ok(ToolOutput::err(e)),
        };
        let inline_text = match args.get("content").and_then(Value::as_str) {
            Some(s) if eff_sensitivity == Sensitivity::Secret => Some(Some(s.to_owned())),
            Some(s) => Some(Some(self.shared.redact(s).await)),
            None => None,
        };
        let mime_type = opt_str(args, "mime_type").map(Some);

        let input = UpdateAssetInput {
            id: asset_id,
            kind: None,
            title,
            summary,
            inline_text,
            mime_type,
            attrs_json,
            tags,
            status: opt_str(args, "status"),
            sensitivity: requested_sensitivity,
        };

        match store.update(input) {
            Ok(rec) => Ok(ToolOutput::ok(
                serde_json::to_string_pretty(&progressive_record_json(
                    &rec,
                    &store,
                    None,
                    MAX_SUMMARY_PREVIEW_CHARS,
                ))
                .unwrap_or_default(),
            )),
            Err(e) => Ok(ToolOutput::err(e.to_string())),
        }
    }

    async fn exec_link(
        &self,
        args: &Value,
        scope: AssetScope,
        ctx: &ToolContext,
    ) -> CoreResult<ToolOutput> {
        let Some(src_id) = opt_str(args, "src_id") else {
            return Ok(ToolOutput::err("link requires 'src_id'"));
        };
        let Some(rel) = opt_str(args, "rel") else {
            return Ok(ToolOutput::err("link requires 'rel'"));
        };
        let Some(dst_id) = opt_str(args, "dst_id") else {
            return Ok(ToolOutput::err("link requires 'dst_id'"));
        };
        let state = match opt_str(args, "link_state") {
            Some(s) => match LinkState::parse_strict(&s) {
                Ok(st) => st,
                Err(e) => return Ok(ToolOutput::err(e.to_string())),
            },
            None => LinkState::Discovered,
        };
        let note = match opt_str(args, "note") {
            Some(n) => self.shared.redact(&n).await,
            None => String::new(),
        };

        let store = match self.shared.open_required_scope_store(scope, ctx, false) {
            Ok(s) => s,
            Err(e) => return Ok(ToolOutput::err(e)),
        };

        let input = LinkAssetInput {
            src_id,
            rel,
            dst_id,
            state,
            evidence_asset_id: opt_str(args, "evidence_asset_id"),
            note,
        };

        match store.link(input) {
            Ok(link) => Ok(ToolOutput::ok(
                serde_json::to_string_pretty(&link).unwrap_or_default(),
            )),
            Err(e) => Ok(ToolOutput::err(e.to_string())),
        }
    }

    async fn exec_promote(
        &self,
        args: &Value,
        scope: AssetScope,
        ctx: &ToolContext,
    ) -> CoreResult<ToolOutput> {
        let Some(asset_id) = opt_str(args, "asset_id") else {
            return Ok(ToolOutput::err("promote requires 'asset_id'"));
        };
        let Some(target_raw) = opt_str(args, "target_scope") else {
            return Ok(ToolOutput::err("promote requires 'target_scope'"));
        };

        let source_store = match self.shared.open_required_scope_store(scope, ctx, false) {
            Ok(s) => s,
            Err(e) => return Ok(ToolOutput::err(e)),
        };

        let target_norm = target_raw.to_ascii_lowercase();
        if target_norm == "fact_cloud" {
            // Hard Rust gate BEFORE touching FactStore or opening facts.db.
            let mut exported = match source_store.export_for_fact_cloud(&asset_id) {
                Ok(exp) => exp,
                Err(e) => return Ok(ToolOutput::err(e.to_string())),
            };

            let Some(facts_dir) = resolve_facts_dir(&self.shared.config, &ctx.env) else {
                return Ok(ToolOutput::err(
                    "Fact Cloud is unconfigured: set QIOQIO_FACTS_DIR or configure m16_asset_space.facts_dir",
                ));
            };
            if let Err(err) = check_untrusted_containment(
                self.shared.config.untrusted_repo,
                &facts_dir,
                &ctx.workspace_root,
                &ctx.work_dir,
            ) {
                return Ok(ToolOutput::err(err));
            }

            exported.title = self.shared.redact(&exported.title).await;
            exported.summary = self.shared.redact(&exported.summary).await;
            exported.tags = self.shared.redact_tags(exported.tags).await;
            if let Some(txt) = exported.inline_text.take() {
                exported.inline_text = Some(self.shared.redact(&txt).await);
            }
            exported.attrs_json = self.shared.redact_attrs(exported.attrs_json).await;

            let fact_store = match FactStore::open_dir(&facts_dir) {
                Ok(s) => s,
                Err(e) => return Ok(ToolOutput::err(e.to_string())),
            };
            let input = build_fact_from_export(
                exported,
                self.shared.origin_from_ctx(ctx),
                &self.shared.config.facts_write_vault,
            );
            return match fact_store.record_fact(input) {
                Ok((fact, notes)) => Ok(ToolOutput::ok(
                    serde_json::to_string_pretty(&json!({
                        "promoted": true,
                        "source_asset_id": asset_id,
                        "source_scope": scope,
                        "target_scope": "fact_cloud",
                        "fact_id": fact.id,
                        "vault": fact.vault,
                        "verification_status": fact.verification_status,
                        "notes": notes,
                    }))
                    .unwrap_or_default(),
                )),
                Err(e) => Ok(ToolOutput::err(e.to_string())),
            };
        }

        let target_scope = match AssetScope::parse_strict(&target_norm) {
            Ok(s) => s,
            Err(e) => return Ok(ToolOutput::err(e.to_string())),
        };

        // Pre-flight check on sensitivity & scope direction BEFORE creating/opening target DB.
        let existing = match source_store.get(&asset_id) {
            Ok(rec) => rec,
            Err(e) => return Ok(ToolOutput::err(e.to_string())),
        };
        if existing.sensitivity == Sensitivity::Secret {
            return Ok(ToolOutput::err(
                AssetError::SecretPromotionForbidden {
                    asset_id: existing.id,
                    target: target_scope.as_str().to_owned(),
                }
                .to_string(),
            ));
        }
        if !scope.can_promote_to(target_scope) {
            return Ok(ToolOutput::err(format!(
                "scope violation: cannot promote asset '{}' from scope '{}' to '{}'",
                existing.id, scope, target_scope
            )));
        }

        let target_store = match self.shared.open_required_scope_store(target_scope, ctx, true) {
            Ok(s) => s,
            Err(e) => return Ok(ToolOutput::err(e)),
        };

        match source_store.promote_to(&asset_id, &target_store) {
            Ok(promoted) => Ok(ToolOutput::ok(
                serde_json::to_string_pretty(&json!({
                    "promoted": true,
                    "source_asset_id": asset_id,
                    "source_scope": scope,
                    "target_scope": target_scope,
                    "asset": progressive_record_json(
                        &promoted,
                        &target_store,
                        None,
                        MAX_SUMMARY_PREVIEW_CHARS,
                    ),
                }))
                .unwrap_or_default(),
            )),
            Err(e) => Ok(ToolOutput::err(e.to_string())),
        }
    }

    fn exec_unlink(
        &self,
        args: &Value,
        scope: AssetScope,
        ctx: &ToolContext,
    ) -> CoreResult<ToolOutput> {
        let Some(link_id) = opt_str(args, "link_id") else {
            return Ok(ToolOutput::err("unlink requires 'link_id'"));
        };
        let store = match self.shared.open_required_scope_store(scope, ctx, false) {
            Ok(s) => s,
            Err(e) => return Ok(ToolOutput::err(e)),
        };
        match store.delete_link(&link_id) {
            Ok(()) => Ok(ToolOutput::ok(
                serde_json::to_string_pretty(&json!({
                    "unlinked": true,
                    "link_id": link_id,
                    "scope": scope,
                }))
                .unwrap_or_default(),
            )),
            Err(e) => Ok(ToolOutput::err(e.to_string())),
        }
    }

    fn exec_delete(
        &self,
        args: &Value,
        scope: AssetScope,
        ctx: &ToolContext,
    ) -> CoreResult<ToolOutput> {
        let Some(asset_id) = opt_str(args, "asset_id") else {
            return Ok(ToolOutput::err("delete requires 'asset_id'"));
        };
        let store = match self.shared.open_required_scope_store(scope, ctx, false) {
            Ok(s) => s,
            Err(e) => return Ok(ToolOutput::err(e)),
        };
        match store.delete(&asset_id) {
            Ok(()) => Ok(ToolOutput::ok(
                serde_json::to_string_pretty(&json!({
                    "deleted": true,
                    "asset_id": asset_id,
                    "scope": scope,
                }))
                .unwrap_or_default(),
            )),
            Err(e) => Ok(ToolOutput::err(e.to_string())),
        }
    }
}

pub struct AssetSearchTool {
    shared: AssetToolShared,
}

impl AssetSearchTool {
    pub(crate) fn new(shared: AssetToolShared) -> Self {
        Self { shared }
    }
}

#[async_trait]
impl Tool for AssetSearchTool {
    fn spec(&self) -> ToolSpec {
        let mut params = BTreeMap::new();
        params.insert(
            "mode".to_owned(),
            json!({
                "type": "string",
                "enum": ["query", "get", "links", "matrix", "graph", "path"],
                "description": "Search mode (default: query). Use 'graph' for multi-hop topology and 'path' for BFS shortest path."
            }),
        );
        params.insert(
            "scope".to_owned(),
            json!({
                "type": "string",
                "enum": ["session", "project", "global", "all"],
                "description": "Scope to search (default: all)"
            }),
        );
        params.insert(
            "query".to_owned(),
            json!({"type": "string", "description": "FTS5 keyword query for mode='query'"}),
        );
        params.insert(
            "kind".to_owned(),
            json!({
                "type": "string",
                "enum": ["file", "image", "document", "snippet", "note", "entity"]
            }),
        );
        params.insert("status".to_owned(), json!({"type": "string"}));
        params.insert(
            "tags".to_owned(),
            json!({"type": "array", "items": {"type": "string"}}),
        );
        params.insert(
            "asset_id".to_owned(),
            json!({"type": "string", "description": "Asset ID for mode='get', 'links', 'graph' (optional root), or 'path' (source node)"}),
        );
        params.insert(
            "dst_id".to_owned(),
            json!({"type": "string", "description": "Destination asset ID for mode='path'"}),
        );
        params.insert(
            "direction".to_owned(),
            json!({
                "type": "string",
                "enum": ["outbound", "inbound", "both"],
                "description": "Traversal direction for mode='graph' (default: both) or mode='path' (default: outbound)"
            }),
        );
        params.insert(
            "max_depth".to_owned(),
            json!({"type": "integer", "minimum": 1, "maximum": 12, "description": "Maximum hop depth for mode='graph' (1..8) or mode='path' (1..12)"}),
        );
        params.insert(
            "exclude_states".to_owned(),
            json!({
                "type": "array",
                "items": {
                    "type": "string",
                    "enum": ["discovered", "untested", "verified", "failed", "obsolete"]
                },
                "description": "Optional link states to exclude during mode='graph' or mode='path' traversal"
            }),
        );
        params.insert(
            "src_kind".to_owned(),
            json!({
                "type": "string",
                "enum": ["file", "image", "document", "snippet", "note", "entity"]
            }),
        );
        params.insert(
            "dst_kind".to_owned(),
            json!({
                "type": "string",
                "enum": ["file", "image", "document", "snippet", "note", "entity"]
            }),
        );
        params.insert("rel".to_owned(), json!({"type": "string"}));
        params.insert(
            "link_state".to_owned(),
            json!({
                "type": "string",
                "enum": ["discovered", "untested", "verified", "failed", "obsolete"]
            }),
        );
        params.insert(
            "include_unlinked_pairs".to_owned(),
            json!({"type": "boolean"}),
        );
        params.insert(
            "sensitivity".to_owned(),
            json!({
                "type": "string",
                "enum": ["normal", "secret"],
                "description": "Optional sensitivity filter for mode='query'"
            }),
        );
        params.insert(
            "limit".to_owned(),
            json!({"type": "integer", "minimum": 1, "maximum": 100}),
        );

        ToolSpec::new(
            "asset_search",
            "Search, inspect, traverse links, query multi-hop subgraphs (`graph`), find shortest paths (`path`), or query the AssetLink coverage matrix (`matrix`) across scoped Asset Space stores (`session`, `project`, `global`, or `all`). Uses progressive disclosure (bounded previews + `local_path`).",
            build_object_schema(params, &[]),
        )
        .with_read_only(true)
    }

    fn is_concurrency_safe(&self) -> bool {
        true
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        let mode = opt_str(&args, "mode").unwrap_or_else(|| "query".to_owned());
        let scope_raw = opt_str(&args, "scope").unwrap_or_else(|| "all".to_owned());

        match mode.to_ascii_lowercase().as_str() {
            "query" => self.exec_query(&args, &scope_raw, ctx),
            "get" => self.exec_get(&args, &scope_raw, ctx),
            "links" => self.exec_links(&args, &scope_raw, ctx),
            "matrix" => self.exec_matrix(&args, &scope_raw, ctx),
            "graph" => self.exec_graph(&args, &scope_raw, ctx),
            "path" => self.exec_path(&args, &scope_raw, ctx),
            other => Ok(ToolOutput::err(format!("unsupported search mode '{other}'"))),
        }
    }
}

impl AssetSearchTool {
    fn resolve_target_stores(
        &self,
        scope_raw: &str,
        ctx: &ToolContext,
    ) -> Result<Vec<(AssetScope, AssetStore)>, String> {
        if scope_raw.eq_ignore_ascii_case("all") {
            return self.shared.open_all_existing_stores(ctx);
        }
        let scope = AssetScope::parse_strict(scope_raw).map_err(|e| e.to_string())?;
        match self.shared.open_scope_store(scope, ctx, false)? {
            Some(store) => Ok(vec![(scope, store)]),
            None => {
                // Ensure explicit scope configuration validity is checked even when DB is absent.
                if self.shared.resolve_dir(scope, ctx).is_none() {
                    return Err(format!(
                        "asset scope '{}' is not configured",
                        scope
                    ));
                }
                Ok(Vec::new())
            }
        }
    }

    fn exec_query(
        &self,
        args: &Value,
        scope_raw: &str,
        ctx: &ToolContext,
    ) -> CoreResult<ToolOutput> {
        let stores = match self.resolve_target_stores(scope_raw, ctx) {
            Ok(s) => s,
            Err(e) => return Ok(ToolOutput::err(e)),
        };

        let kind = match opt_str(args, "kind") {
            Some(k) => match AssetKind::parse_strict(&k) {
                Ok(val) => Some(val),
                Err(e) => return Ok(ToolOutput::err(e.to_string())),
            },
            None => None,
        };
        let limit = args
            .get("limit")
            .and_then(Value::as_u64)
            .unwrap_or(20)
            .clamp(1, 100) as usize;
        let sensitivity = match opt_str(args, "sensitivity") {
            Some(s) => match Sensitivity::parse_strict(&s) {
                Ok(val) => Some(val),
                Err(e) => return Ok(ToolOutput::err(e.to_string())),
            },
            None => None,
        };
        let query_text = opt_str(args, "query").unwrap_or_default();
        let query_spec = AssetQuery {
            query: query_text.clone(),
            kind,
            status: opt_str(args, "status"),
            tags: opt_str_vec(args, "tags"),
            sensitivity,
            limit,
            ..Default::default()
        };

        let mut merged: Vec<(Option<f64>, String, String, Value)> = Vec::new();
        for (_scope, store) in &stores {
            let hits = match store.search_hits(&query_spec) {
                Ok(h) => h,
                Err(e) => return Ok(ToolOutput::err(e.to_string())),
            };
            for hit in hits {
                let item = progressive_record_json(
                    &hit.asset,
                    store,
                    hit.bm25_rank,
                    MAX_SUMMARY_PREVIEW_CHARS,
                );
                merged.push((
                    hit.bm25_rank,
                    hit.asset.updated_at.clone(),
                    hit.asset.id.clone(),
                    item,
                ));
            }
        }

        if query_text.trim().is_empty() {
            merged.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.2.cmp(&b.2)));
        } else {
            merged.sort_by(|a, b| {
                let ra = a.0.unwrap_or(0.0);
                let rb = b.0.unwrap_or(0.0);
                ra.total_cmp(&rb)
                    .then_with(|| b.1.cmp(&a.1))
                    .then_with(|| a.2.cmp(&b.2))
            });
        }
        merged.truncate(limit);

        let results: Vec<Value> = merged.into_iter().map(|(_, _, _, item)| item).collect();
        let scopes_searched: Vec<&str> = stores.iter().map(|(s, _)| s.as_str()).collect();
        Ok(ToolOutput::ok(
            serde_json::to_string_pretty(&json!({
                "mode": "query",
                "scopes_searched": scopes_searched,
                "count": results.len(),
                "results": results,
            }))
            .unwrap_or_default(),
        ))
    }

    fn exec_get(
        &self,
        args: &Value,
        scope_raw: &str,
        ctx: &ToolContext,
    ) -> CoreResult<ToolOutput> {
        let Some(asset_id) = opt_str(args, "asset_id") else {
            return Ok(ToolOutput::err("mode='get' requires 'asset_id'"));
        };
        let stores = match self.resolve_target_stores(scope_raw, ctx) {
            Ok(s) => s,
            Err(e) => return Ok(ToolOutput::err(e)),
        };

        for (_scope, store) in &stores {
            match store.get_detail(&asset_id) {
                Ok(detail) => {
                    return Ok(ToolOutput::ok(
                        serde_json::to_string_pretty(&progressive_detail_json(&detail, store))
                            .unwrap_or_default(),
                    ));
                }
                Err(AssetError::NotFound(_)) => continue,
                Err(e) => return Ok(ToolOutput::err(e.to_string())),
            }
        }
        Ok(ToolOutput::err(format!("asset not found: {asset_id}")))
    }

    fn exec_links(
        &self,
        args: &Value,
        scope_raw: &str,
        ctx: &ToolContext,
    ) -> CoreResult<ToolOutput> {
        let Some(asset_id) = opt_str(args, "asset_id") else {
            return Ok(ToolOutput::err("mode='links' requires 'asset_id'"));
        };
        let stores = match self.resolve_target_stores(scope_raw, ctx) {
            Ok(s) => s,
            Err(e) => return Ok(ToolOutput::err(e)),
        };

        for (scope, store) in &stores {
            match store.links(&asset_id) {
                Ok(links) => {
                    return Ok(ToolOutput::ok(
                        serde_json::to_string_pretty(&json!({
                            "mode": "links",
                            "asset_id": asset_id,
                            "scope": scope,
                            "count": links.len(),
                            "links": links,
                        }))
                        .unwrap_or_default(),
                    ));
                }
                Err(AssetError::NotFound(_)) => continue,
                Err(e) => return Ok(ToolOutput::err(e.to_string())),
            }
        }
        Ok(ToolOutput::err(format!("asset not found: {asset_id}")))
    }

    fn exec_matrix(
        &self,
        args: &Value,
        scope_raw: &str,
        ctx: &ToolContext,
    ) -> CoreResult<ToolOutput> {
        let stores = match self.resolve_target_stores(scope_raw, ctx) {
            Ok(s) => s,
            Err(e) => return Ok(ToolOutput::err(e)),
        };

        let src_kind = match opt_str(args, "src_kind") {
            Some(k) => match AssetKind::parse_strict(&k) {
                Ok(val) => Some(val),
                Err(e) => return Ok(ToolOutput::err(e.to_string())),
            },
            None => None,
        };
        let dst_kind = match opt_str(args, "dst_kind") {
            Some(k) => match AssetKind::parse_strict(&k) {
                Ok(val) => Some(val),
                Err(e) => return Ok(ToolOutput::err(e.to_string())),
            },
            None => None,
        };
        let state = match opt_str(args, "link_state") {
            Some(s) => match LinkState::parse_strict(&s) {
                Ok(val) => Some(val),
                Err(e) => return Ok(ToolOutput::err(e.to_string())),
            },
            None => None,
        };
        let query = AssetMatrixQuery {
            src_kind,
            dst_kind,
            rel: opt_str(args, "rel"),
            state,
            include_unlinked_pairs: args
                .get("include_unlinked_pairs")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        };

        let mut combined_rows: Vec<Value> = Vec::new();
        let mut combined_missing: Vec<Value> = Vec::new();
        let mut summary = AssetMatrixSummary::default();

        for (scope, store) in &stores {
            let res: AssetMatrixResult = match store.matrix(&query) {
                Ok(r) => r,
                Err(e) => return Ok(ToolOutput::err(e.to_string())),
            };
            summary.discovered += res.summary.discovered;
            summary.untested += res.summary.untested;
            summary.verified += res.summary.verified;
            summary.failed += res.summary.failed;
            summary.obsolete += res.summary.obsolete;
            summary.total_links += res.summary.total_links;

            for row in res.rows {
                combined_rows.push(matrix_row_with_scope(*scope, row));
            }
            for missing in res.missing_pairs {
                combined_missing.push(missing_pair_with_scope(*scope, missing));
            }
        }

        let scopes_searched: Vec<&str> = stores.iter().map(|(s, _)| s.as_str()).collect();
        Ok(ToolOutput::ok(
            serde_json::to_string_pretty(&json!({
                "mode": "matrix",
                "scopes_searched": scopes_searched,
                "summary": summary,
                "rows": combined_rows,
                "missing_pairs": combined_missing,
            }))
            .unwrap_or_default(),
        ))
    }

    fn exec_graph(
        &self,
        args: &Value,
        scope_raw: &str,
        ctx: &ToolContext,
    ) -> CoreResult<ToolOutput> {
        let stores = match self.resolve_target_stores(scope_raw, ctx) {
            Ok(s) => s,
            Err(e) => return Ok(ToolOutput::err(e)),
        };
        let direction = match opt_str(args, "direction") {
            Some(raw) => match AssetGraphDirection::parse_strict(&raw) {
                Ok(d) => d,
                Err(e) => return Ok(ToolOutput::err(e.to_string())),
            },
            None => AssetGraphDirection::Both,
        };
        let kind = match opt_str(args, "kind") {
            Some(k) => match AssetKind::parse_strict(&k) {
                Ok(val) => Some(val),
                Err(e) => return Ok(ToolOutput::err(e.to_string())),
            },
            None => None,
        };
        let states = match opt_str(args, "link_state") {
            Some(s) => match LinkState::parse_strict(&s) {
                Ok(val) => vec![val],
                Err(e) => return Ok(ToolOutput::err(e.to_string())),
            },
            None => Vec::new(),
        };
        let mut exclude_states = Vec::new();
        for raw in opt_str_vec(args, "exclude_states") {
            match LinkState::parse_strict(&raw) {
                Ok(val) => exclude_states.push(val),
                Err(e) => return Ok(ToolOutput::err(e.to_string())),
            }
        }
        let query = AssetGraphQuery {
            root_id: opt_str(args, "asset_id"),
            direction,
            max_depth: args
                .get("max_depth")
                .and_then(Value::as_u64)
                .map_or(3, |v| v.clamp(1, 8) as usize),
            max_nodes: args
                .get("limit")
                .and_then(Value::as_u64)
                .map_or(64, |v| v.clamp(1, 256) as usize),
            kind,
            rel: opt_str(args, "rel"),
            states,
            exclude_states,
        };

        if let Some(ref root_id) = query.root_id {
            for (scope, store) in &stores {
                match store.graph(&query) {
                    Ok(res) => {
                        let topology_lines = format_graph_lines(&res);
                        return Ok(ToolOutput::ok(
                            serde_json::to_string_pretty(&json!({
                                "mode": "graph",
                                "scope": scope,
                                "root_id": res.root_id,
                                "truncated": res.truncated,
                                "summary": res.summary,
                                "nodes": res.nodes,
                                "edges": res.edges,
                                "topology_lines": topology_lines,
                            }))
                            .unwrap_or_default(),
                        ));
                    }
                    Err(AssetError::NotFound(_)) => continue,
                    Err(e) => return Ok(ToolOutput::err(e.to_string())),
                }
            }
            return Ok(ToolOutput::err(format!("asset not found: {root_id}")));
        }

        let mut graphs = Vec::new();
        for (scope, store) in &stores {
            let res = match store.graph(&query) {
                Ok(r) => r,
                Err(e) => return Ok(ToolOutput::err(e.to_string())),
            };
            let topology_lines = format_graph_lines(&res);
            graphs.push(json!({
                "scope": scope,
                "truncated": res.truncated,
                "summary": res.summary,
                "nodes": res.nodes,
                "edges": res.edges,
                "topology_lines": topology_lines,
            }));
        }
        let scopes_searched: Vec<&str> = stores.iter().map(|(s, _)| s.as_str()).collect();
        Ok(ToolOutput::ok(
            serde_json::to_string_pretty(&json!({
                "mode": "graph",
                "scopes_searched": scopes_searched,
                "graphs": graphs,
            }))
            .unwrap_or_default(),
        ))
    }

    fn exec_path(
        &self,
        args: &Value,
        scope_raw: &str,
        ctx: &ToolContext,
    ) -> CoreResult<ToolOutput> {
        let Some(src_id) = opt_str(args, "asset_id") else {
            return Ok(ToolOutput::err("mode='path' requires 'asset_id' (source node)"));
        };
        let Some(dst_id) = opt_str(args, "dst_id") else {
            return Ok(ToolOutput::err("mode='path' requires 'dst_id' (destination node)"));
        };
        let stores = match self.resolve_target_stores(scope_raw, ctx) {
            Ok(s) => s,
            Err(e) => return Ok(ToolOutput::err(e)),
        };
        let direction = match opt_str(args, "direction") {
            Some(raw) => match AssetGraphDirection::parse_strict(&raw) {
                Ok(d) => d,
                Err(e) => return Ok(ToolOutput::err(e.to_string())),
            },
            None => AssetGraphDirection::Outbound,
        };
        let states = match opt_str(args, "link_state") {
            Some(s) => match LinkState::parse_strict(&s) {
                Ok(val) => vec![val],
                Err(e) => return Ok(ToolOutput::err(e.to_string())),
            },
            None => Vec::new(),
        };
        let mut exclude_states = Vec::new();
        for raw in opt_str_vec(args, "exclude_states") {
            match LinkState::parse_strict(&raw) {
                Ok(val) => exclude_states.push(val),
                Err(e) => return Ok(ToolOutput::err(e.to_string())),
            }
        }
        let mut query = AssetPathQuery::new(&src_id, &dst_id);
        query.direction = direction;
        query.max_depth = args
            .get("max_depth")
            .and_then(Value::as_u64)
            .map_or(6, |v| v.clamp(1, 12) as usize);
        if let Some(rel) = opt_str(args, "rel") {
            query.rels.push(rel);
        }
        query.states = states;
        query.exclude_states = exclude_states;

        for (scope, store) in &stores {
            match store.shortest_path(&query) {
                Ok(res) => {
                    let path_chain = format_path_chain(&res);
                    return Ok(ToolOutput::ok(
                        serde_json::to_string_pretty(&json!({
                            "mode": "path",
                            "scope": scope,
                            "found": res.found,
                            "src_id": res.src_id,
                            "dst_id": res.dst_id,
                            "hop_count": res.hop_count,
                            "path_chain": path_chain,
                            "nodes": res.nodes,
                            "steps": res.steps,
                        }))
                        .unwrap_or_default(),
                    ));
                }
                Err(AssetError::NotFound(_)) => continue,
                Err(e) => return Ok(ToolOutput::err(e.to_string())),
            }
        }
        Ok(ToolOutput::err(format!(
            "assets '{src_id}' and '{dst_id}' were not found in the same scope"
        )))
    }
}

fn format_graph_lines(res: &qioqio_assets::AssetGraphResult) -> Vec<String> {
    let titles: BTreeMap<&str, &str> = res
        .nodes
        .iter()
        .map(|n| (n.id.as_str(), n.title.as_str()))
        .collect();
    res.edges
        .iter()
        .take(64)
        .map(|e| {
            let src = titles.get(e.src_id.as_str()).copied().unwrap_or(&e.src_id);
            let dst = titles.get(e.dst_id.as_str()).copied().unwrap_or(&e.dst_id);
            format!("{src} --({}:{})--> {dst}", e.rel, e.state)
        })
        .collect()
}

fn format_path_chain(res: &qioqio_assets::AssetPathResult) -> Option<String> {
    if !res.found || res.nodes.is_empty() {
        return None;
    }
    let mut parts = vec![res.nodes[0].title.clone()];
    for ((prev, next), step) in res
        .nodes
        .iter()
        .zip(res.nodes.iter().skip(1))
        .zip(res.steps.iter())
    {
        if step.src_id == prev.id {
            parts.push(format!("--({}:{})--> {}", step.rel, step.state, next.title));
        } else {
            parts.push(format!("<--({}:{})-- {}", step.rel, step.state, next.title));
        }
    }
    Some(parts.join(" "))
}

fn matrix_row_with_scope(scope: AssetScope, row: AssetMatrixRow) -> Value {
    let mut val = serde_json::to_value(row).unwrap_or_else(|_| json!({}));
    if let Some(map) = val.as_object_mut() {
        map.insert("scope".to_owned(), json!(scope));
    }
    val
}

fn missing_pair_with_scope(scope: AssetScope, pair: AssetMatrixMissingPair) -> Value {
    let mut val = serde_json::to_value(pair).unwrap_or_else(|_| json!({}));
    if let Some(map) = val.as_object_mut() {
        map.insert("scope".to_owned(), json!(scope));
    }
    val
}
