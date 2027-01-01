use std::path::Path;

use chrono::Utc;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use uuid::Uuid;

use crate::error::{AssetError, AssetResult};
use crate::model::{
    AssetKind, AssetLink, AssetRecord, AssetScope, AssetStoreConfig, FactCloudExportRecord,
    LinkAssetInput, NewAssetInput, Sensitivity, StorageMode, UpdateAssetInput, UpsertMatchPolicy,
    UpsertResult,
};
use serde_json::Value;

use super::AssetStore;
use super::blobs::{
    delete_blob_if_unreferenced, validate_external_path, write_blob_from_bytes,
    write_blob_from_path,
};
use super::schema::{
    ASSET_SELECT_COLS, delete_fts_row, load_asset_by_id, map_asset_row, map_link_row,
    upsert_fts_row,
};

pub(crate) fn put_asset(
    conn: &mut Connection,
    scope: AssetScope,
    store_root: Option<&Path>,
    config: &AssetStoreConfig,
    input: NewAssetInput,
) -> AssetResult<AssetRecord> {
    let title = input.title.trim().to_owned();
    if title.is_empty() {
        return Err(AssetError::Validation("asset title must not be empty".to_owned()));
    }
    let summary = input.summary.trim().to_owned();
    let status = input
        .status
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("active")
        .to_owned();

    let (blob_sha256, external_path, inline_text, size_bytes) = match input.storage_mode {
        StorageMode::ManagedBlob => {
            let root = store_root.ok_or_else(|| {
                AssetError::Storage(
                    "managed_blob storage requires a filesystem-backed AssetStore".to_owned(),
                )
            })?;
            let (sha256, size) = if let Some(bytes) = input.source_bytes.as_deref() {
                write_blob_from_bytes(root, bytes, config.max_blob_bytes)?
            } else if let Some(path) = input.source_path.as_deref() {
                let canon =
                    validate_external_path(path, config.allowed_external_roots.as_deref())?;
                write_blob_from_path(root, &canon, config.max_blob_bytes)?
            } else {
                return Err(AssetError::Validation(
                    "managed_blob requires source_bytes or source_path".to_owned(),
                ));
            };
            (Some(sha256), None, input.inline_text, size)
        }
        StorageMode::ExternalRef => {
            let raw = input
                .external_path
                .as_deref()
                .or(input.source_path.as_deref())
                .ok_or_else(|| {
                    AssetError::Validation(
                        "external_ref requires external_path or source_path".to_owned(),
                    )
                })?;
            let canon =
                validate_external_path(raw, config.allowed_external_roots.as_deref())?;
            let size = std::fs::metadata(&canon).map(|m| m.len()).unwrap_or(0);
            (
                None,
                Some(canon.to_string_lossy().into_owned()),
                input.inline_text,
                size,
            )
        }
        StorageMode::Inline => {
            let text = input.inline_text.ok_or_else(|| {
                AssetError::Validation("inline storage requires inline_text".to_owned())
            })?;
            let size = text.len() as u64;
            (None, None, Some(text), size)
        }
    };

    let clean_tags = normalize_tags(input.tags);
    let now = Utc::now().to_rfc3339();
    let id = Uuid::new_v4().to_string();

    let tx_res = (|| -> AssetResult<AssetRecord> {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO assets(
                id, scope, kind, title, summary, storage_mode,
                blob_sha256, external_path, inline_text, mime_type, size_bytes,
                attrs_json, tags_json, status, sensitivity, created_at, updated_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?16)",
            params![
                id,
                scope.as_str(),
                input.kind.as_str(),
                title,
                summary,
                input.storage_mode.as_str(),
                blob_sha256,
                external_path,
                inline_text,
                input.mime_type.as_deref().map(str::trim).filter(|s| !s.is_empty()),
                size_bytes as i64,
                serde_json::to_string(&input.attrs_json)?,
                serde_json::to_string(&clean_tags)?,
                status,
                input.sensitivity.as_str(),
                now,
            ],
        )?;
        let record = load_asset_by_id(&tx, &id)?
            .ok_or_else(|| AssetError::Storage("inserted asset missing inside tx".to_owned()))?;
        upsert_fts_row(&tx, &record)?;
        tx.commit()?;
        Ok(record)
    })();

    if tx_res.is_err()
        && let (Some(root), Some(sha)) = (store_root, blob_sha256.as_deref())
    {
        let refs: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM assets WHERE blob_sha256 = ?1",
                params![sha],
                |r| r.get(0),
            )
            .unwrap_or(1);
        let _ = delete_blob_if_unreferenced(root, sha, refs);
    }

    tx_res
}

pub(crate) fn update_asset(
    conn: &mut Connection,
    input: UpdateAssetInput,
) -> AssetResult<AssetRecord> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let existing = load_asset_by_id(&tx, input.id.trim())?
        .ok_or_else(|| AssetError::NotFound(input.id.clone()))?;

    let kind = input.kind.unwrap_or(existing.kind);
    let title = match input.title {
        Some(t) => {
            let trimmed = t.trim().to_owned();
            if trimmed.is_empty() {
                return Err(AssetError::Validation(
                    "asset title must not be empty".to_owned(),
                ));
            }
            trimmed
        }
        None => existing.title.clone(),
    };
    let summary = match input.summary {
        Some(s) => s.trim().to_owned(),
        None => existing.summary.clone(),
    };
    let inline_text = match input.inline_text {
        Some(opt) => opt,
        None => existing.inline_text.clone(),
    };
    let mime_type = match input.mime_type {
        Some(opt) => opt
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned),
        None => existing.mime_type.clone(),
    };
    let attrs_json = input.attrs_json.unwrap_or(existing.attrs_json);
    let tags = match input.tags {
        Some(t) => normalize_tags(t),
        None => existing.tags,
    };
    let status = match input.status {
        Some(s) => {
            let trimmed = s.trim().to_owned();
            if trimmed.is_empty() {
                return Err(AssetError::Validation(
                    "asset status must not be empty".to_owned(),
                ));
            }
            trimmed
        }
        None => existing.status,
    };
    if existing.sensitivity == Sensitivity::Secret
        && input.sensitivity == Some(Sensitivity::Normal)
    {
        return Err(AssetError::SecretPromotionForbidden {
            asset_id: existing.id,
            target: "normal".to_owned(),
        });
    }
    let sensitivity = input.sensitivity.unwrap_or(existing.sensitivity);
    let size_bytes = if existing.storage_mode == StorageMode::Inline {
        inline_text.as_deref().map_or(0, str::len) as u64
    } else {
        existing.size_bytes
    };
    let now = Utc::now().to_rfc3339();

    tx.execute(
        "UPDATE assets SET
            kind = ?1,
            title = ?2,
            summary = ?3,
            inline_text = ?4,
            mime_type = ?5,
            size_bytes = ?6,
            attrs_json = ?7,
            tags_json = ?8,
            status = ?9,
            sensitivity = ?10,
            updated_at = ?11
         WHERE id = ?12",
        params![
            kind.as_str(),
            title,
            summary,
            inline_text,
            mime_type,
            size_bytes as i64,
            serde_json::to_string(&attrs_json)?,
            serde_json::to_string(&tags)?,
            status,
            sensitivity.as_str(),
            now,
            existing.id,
        ],
    )?;

    let updated = load_asset_by_id(&tx, &existing.id)?
        .ok_or_else(|| AssetError::NotFound(existing.id.clone()))?;
    upsert_fts_row(&tx, &updated)?;
    tx.commit()?;
    Ok(updated)
}

fn scalar_attr_string(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => {
            let trimmed = s.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        }
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn find_upsert_target(
    conn: &Connection,
    kind: AssetKind,
    title: &str,
    attrs: &std::collections::BTreeMap<String, Value>,
    policy: &UpsertMatchPolicy,
) -> AssetResult<Option<AssetRecord>> {
    if let UpsertMatchPolicy::ByKindAndAttr { key } = policy {
        let attr_key = key.trim();
        if !attr_key.is_empty()
            && let Some(expected) = attrs.get(attr_key).and_then(scalar_attr_string)
        {
            let sql = format!(
                "SELECT {ASSET_SELECT_COLS} FROM assets WHERE kind = ?1 ORDER BY updated_at DESC, seq DESC"
            );
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map(params![kind.as_str()], map_asset_row)?;
            for row in rows {
                let rec = row?;
                if rec
                    .attrs_json
                    .get(attr_key)
                    .and_then(scalar_attr_string)
                    .is_some_and(|v| v.eq_ignore_ascii_case(&expected))
                {
                    return Ok(Some(rec));
                }
            }
            return Ok(None);
        }
    }

    let sql = format!(
        "SELECT {ASSET_SELECT_COLS} FROM assets WHERE kind = ?1 AND lower(title) = lower(?2) ORDER BY updated_at DESC, seq DESC LIMIT 1"
    );
    conn.query_row(&sql, params![kind.as_str(), title.trim()], map_asset_row)
        .optional()
        .map_err(AssetError::from)
}

pub(crate) fn upsert_asset(
    conn: &mut Connection,
    scope: AssetScope,
    store_root: Option<&Path>,
    config: &AssetStoreConfig,
    input: NewAssetInput,
    policy: &UpsertMatchPolicy,
) -> AssetResult<UpsertResult> {
    let trimmed_title = input.title.trim().to_owned();
    if trimmed_title.is_empty() {
        return Err(AssetError::Validation(
            "asset title must not be empty".to_owned(),
        ));
    }

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let existing_opt =
        find_upsert_target(&tx, input.kind, &trimmed_title, &input.attrs_json, policy)?;
    drop(tx);
    if let Some(existing) = existing_opt {
        let mut merged_attrs = existing.attrs_json.clone();
        for (k, v) in input.attrs_json {
            let skip_empty = match &v {
                Value::Null => true,
                Value::String(s) => s.trim().is_empty(),
                _ => false,
            };
            if !skip_empty || !merged_attrs.contains_key(&k) {
                merged_attrs.insert(k, v);
            }
        }
        let mut merged_tags = existing.tags.clone();
        merged_tags.extend(input.tags);
        let merged_tags = normalize_tags(merged_tags);

        let next_summary = if input.summary.trim().is_empty() {
            None
        } else {
            Some(input.summary)
        };
        let next_inline = if existing.storage_mode == StorageMode::Inline {
            input
                .inline_text
                .filter(|s| !s.trim().is_empty())
                .map(Some)
        } else {
            None
        };
        let next_sensitivity = if existing.sensitivity == Sensitivity::Secret
            || input.sensitivity == Sensitivity::Secret
        {
            Some(Sensitivity::Secret)
        } else {
            None
        };
        let next_title = if matches!(policy, UpsertMatchPolicy::ByKindAndAttr { .. }) {
            Some(trimmed_title)
        } else {
            None
        };

        let updated = update_asset(
            conn,
            UpdateAssetInput {
                id: existing.id,
                kind: None,
                title: next_title,
                summary: next_summary,
                inline_text: next_inline,
                mime_type: input.mime_type.map(Some),
                attrs_json: Some(merged_attrs),
                tags: Some(merged_tags),
                status: input.status,
                sensitivity: next_sensitivity,
            },
        )?;
        return Ok(UpsertResult {
            record: updated,
            created: false,
        });
    }

    let record = put_asset(conn, scope, store_root, config, input)?;
    Ok(UpsertResult {
        record,
        created: true,
    })
}

pub(crate) fn delete_asset(
    conn: &mut Connection,
    store_root: Option<&Path>,
    asset_id: &str,
) -> AssetResult<()> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let existing = load_asset_by_id(&tx, asset_id.trim())?
        .ok_or_else(|| AssetError::NotFound(asset_id.to_owned()))?;

    delete_fts_row(&tx, existing.seq)?;
    tx.execute("DELETE FROM assets WHERE id = ?1", params![existing.id])?;

    let remaining_blob_refs: i64 = if let Some(ref sha) = existing.blob_sha256 {
        tx.query_row(
            "SELECT COUNT(*) FROM assets WHERE blob_sha256 = ?1",
            params![sha],
            |r| r.get(0),
        )?
    } else {
        0
    };
    if let (Some(root), Some(sha)) = (store_root, existing.blob_sha256.as_deref()) {
        tx.commit()?;
        delete_blob_if_unreferenced(root, sha, remaining_blob_refs)?;
        return Ok(());
    }
    tx.commit()?;

    Ok(())
}

pub(crate) fn upsert_link(conn: &mut Connection, input: LinkAssetInput) -> AssetResult<AssetLink> {
    let src_id = input.src_id.trim().to_owned();
    let rel = input.rel.trim().to_owned();
    let dst_id = input.dst_id.trim().to_owned();
    if src_id.is_empty() || rel.is_empty() || dst_id.is_empty() {
        return Err(AssetError::Validation(
            "link src_id, rel, and dst_id must not be empty".to_owned(),
        ));
    }
    let evidence_id = input
        .evidence_asset_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let note = input.note.trim().to_owned();
    let now = Utc::now().to_rfc3339();
    let new_id = Uuid::new_v4().to_string();

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let src_id = load_asset_by_id(&tx, &src_id)?
        .ok_or_else(|| AssetError::NotFound(src_id.clone()))?
        .id;
    let dst_id = load_asset_by_id(&tx, &dst_id)?
        .ok_or_else(|| AssetError::NotFound(dst_id.clone()))?
        .id;
    let evidence_id = match evidence_id {
        Some(ev_id) => Some(
            load_asset_by_id(&tx, &ev_id)?
                .ok_or_else(|| AssetError::NotFound(ev_id.clone()))?
                .id,
        ),
        None => None,
    };

    tx.execute(
        "INSERT INTO asset_links(id, src_id, rel, dst_id, state, evidence_asset_id, note, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
         ON CONFLICT(src_id, rel, dst_id) DO UPDATE SET
             state = excluded.state,
             evidence_asset_id = excluded.evidence_asset_id,
             note = excluded.note,
             updated_at = excluded.updated_at",
        params![
            new_id,
            src_id,
            rel,
            dst_id,
            input.state.as_str(),
            evidence_id,
            note,
            now,
        ],
    )?;

    let link = tx
        .query_row(
            "SELECT id, src_id, rel, dst_id, state, evidence_asset_id, note, updated_at
             FROM asset_links WHERE src_id = ?1 AND rel = ?2 AND dst_id = ?3",
            params![src_id, rel, dst_id],
            map_link_row,
        )
        .optional()?
        .ok_or_else(|| AssetError::Storage("upserted asset_link missing inside tx".to_owned()))?;

    tx.commit()?;
    Ok(link)
}

pub(crate) fn delete_link(conn: &mut Connection, link_id: &str) -> AssetResult<()> {
    let trimmed = link_id.trim();
    if trimmed.is_empty() {
        return Err(AssetError::Validation(
            "link_id must not be empty".to_owned(),
        ));
    }
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let affected = tx.execute("DELETE FROM asset_links WHERE id = ?1", params![trimmed])?;
    if affected == 0 {
        return Err(AssetError::NotFound(trimmed.to_owned()));
    }
    tx.commit()?;
    Ok(())
}

pub(crate) fn promote_asset_to(
    source: &AssetStore,
    asset_id: &str,
    target: &AssetStore,
) -> AssetResult<AssetRecord> {
    let asset = source.get(asset_id)?;

    // Hard Rust-enforced promotion boundary: unconditional before touching destination DB or blobs.
    if asset.sensitivity == Sensitivity::Secret {
        return Err(AssetError::SecretPromotionForbidden {
            asset_id: asset.id,
            target: target.scope().as_str().to_owned(),
        });
    }

    if !source.scope().can_promote_to(target.scope()) {
        return Err(AssetError::ScopeViolation(format!(
            "cannot promote asset '{}' from scope '{}' to '{}'",
            asset.id,
            source.scope(),
            target.scope()
        )));
    }

    let source_path = match asset.storage_mode {
        StorageMode::ManagedBlob => {
            let root = source.root_dir().ok_or_else(|| {
                AssetError::Storage(
                    "source store has no filesystem root for managed_blob promotion".to_owned(),
                )
            })?;
            let p = asset.resolved_local_path(root).ok_or_else(|| {
                AssetError::Storage(format!(
                    "managed_blob asset '{}' has invalid or missing blob_sha256",
                    asset.id
                ))
            })?;
            if !p.is_file() {
                return Err(AssetError::NotFound(format!(
                    "blob file missing for asset '{}' at '{}'",
                    asset.id,
                    p.display()
                )));
            }
            Some(p)
        }
        StorageMode::ExternalRef | StorageMode::Inline => None,
    };

    let external_path = if asset.storage_mode == StorageMode::ExternalRef {
        asset.external_path.as_deref().map(std::path::PathBuf::from)
    } else {
        None
    };

    target.put(NewAssetInput {
        kind: asset.kind,
        title: asset.title,
        summary: asset.summary,
        storage_mode: asset.storage_mode,
        source_bytes: None,
        source_path,
        external_path,
        inline_text: asset.inline_text,
        mime_type: asset.mime_type,
        attrs_json: asset.attrs_json,
        tags: asset.tags,
        status: Some(asset.status),
        sensitivity: Sensitivity::Normal,
    })
}

pub(crate) fn export_for_fact_cloud(
    source: &AssetStore,
    asset_id: &str,
) -> AssetResult<FactCloudExportRecord> {
    let asset = source.get(asset_id)?;

    // Hard Rust-enforced Fact Cloud export boundary.
    if asset.sensitivity == Sensitivity::Secret {
        return Err(AssetError::SecretPromotionForbidden {
            asset_id: asset.id,
            target: "fact_cloud".to_owned(),
        });
    }

    let resolved_local_path = source
        .root_dir()
        .and_then(|root| asset.resolved_local_path(root));

    Ok(FactCloudExportRecord {
        asset_id: asset.id,
        scope: asset.scope,
        kind: asset.kind,
        title: asset.title,
        summary: asset.summary,
        inline_text: asset.inline_text,
        resolved_local_path,
        blob_sha256: asset.blob_sha256,
        mime_type: asset.mime_type,
        size_bytes: asset.size_bytes,
        attrs_json: asset.attrs_json,
        tags: asset.tags,
        created_at: asset.created_at,
        updated_at: asset.updated_at,
    })
}

fn normalize_tags(tags: Vec<String>) -> Vec<String> {
    let mut out = Vec::new();
    for raw in tags {
        let trimmed = raw.trim();
        if !trimmed.is_empty() && !out.iter().any(|t: &String| t == trimmed) {
            out.push(trimmed.to_owned());
        }
    }
    out
}
