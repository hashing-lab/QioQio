use std::path::Path;

use chrono::Utc;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use uuid::Uuid;

use crate::error::{AssetError, AssetResult};
use crate::model::{
    AssetLink, AssetRecord, AssetScope, AssetStoreConfig, FactCloudExportRecord, LinkAssetInput,
    NewAssetInput, Sensitivity, StorageMode, UpdateAssetInput,
};

use super::AssetStore;
use super::blobs::{
    delete_blob_if_unreferenced, validate_external_path, write_blob_from_bytes,
    write_blob_from_path,
};
use super::schema::{delete_fts_row, load_asset_by_id, map_link_row, upsert_fts_row};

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
                write_blob_from_path(root, path, config.max_blob_bytes)?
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
            title = ?1,
            summary = ?2,
            inline_text = ?3,
            mime_type = ?4,
            size_bytes = ?5,
            attrs_json = ?6,
            tags_json = ?7,
            status = ?8,
            sensitivity = ?9,
            updated_at = ?10
         WHERE id = ?11",
        params![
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
    tx.commit()?;

    if let (Some(root), Some(sha)) = (store_root, existing.blob_sha256.as_deref()) {
        delete_blob_if_unreferenced(root, sha, remaining_blob_refs)?;
    }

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
    ensure_asset_exists(&tx, &src_id)?;
    ensure_asset_exists(&tx, &dst_id)?;
    if let Some(ref ev_id) = evidence_id {
        ensure_asset_exists(&tx, ev_id)?;
    }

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

fn ensure_asset_exists(conn: &Connection, asset_id: &str) -> AssetResult<()> {
    let exists: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM assets WHERE id = ?1)",
        params![asset_id],
        |r| r.get(0),
    )?;
    if !exists {
        return Err(AssetError::NotFound(asset_id.to_owned()));
    }
    Ok(())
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
